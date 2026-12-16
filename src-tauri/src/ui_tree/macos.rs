use std::collections::VecDeque;
use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr;
use std::time::{Duration, Instant};

use crate::coords::{rect_to_normalized, MonitorBounds};
use crate::ui_tree::{point_in_bounds, redact_sensitive_text, UiElementSummary, UiTreeSnapshot};

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFArrayRef = *const c_void;
type AXUIElementRef = *const c_void;
type AXError = i32;

const K_AX_ERROR_SUCCESS: AXError = 0;
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_AX_VALUE_CGPOINT_TYPE: u32 = 1;
const K_AX_VALUE_CGSIZE_TYPE: u32 = 2;

const MAX_NODES_VISITED: usize = 220;
const MAX_COLLECTED: usize = 60;
const MAX_DEPTH: usize = 9;
const LOOP_DEADLINE_MS: u64 = 380;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXValueGetValue(value: CFTypeRef, value_type: u32, value_ptr: *mut c_void) -> u8;
    fn AXUIElementGetTypeID() -> usize;
    fn AXValueGetTypeID() -> usize;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFStringCreateWithCString(
        alloc: CFTypeRef,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> u8;
    fn CFStringGetTypeID() -> usize;
    fn CFArrayGetCount(the_array: CFArrayRef) -> isize;
    fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: isize) -> CFTypeRef;
    fn CFArrayGetTypeID() -> usize;
    fn CFBooleanGetValue(boolean: CFTypeRef) -> u8;
    fn CFBooleanGetTypeID() -> usize;
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
}

struct CfOwned(CFTypeRef);

impl CfOwned {
    fn retain(ptr_val: CFTypeRef) -> Option<Self> {
        if ptr_val.is_null() {
            None
        } else {
            unsafe { Some(Self(CFRetain(ptr_val))) }
        }
    }

    fn as_ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for CfOwned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CFRelease(self.0);
            }
        }
    }
}

fn cf_string(s: &str) -> Option<CfOwned> {
    let cstr = CString::new(s).ok()?;
    let ptr_val =
        unsafe { CFStringCreateWithCString(ptr::null(), cstr.as_ptr(), K_CF_STRING_ENCODING_UTF8) };
    if ptr_val.is_null() {
        None
    } else {
        Some(CfOwned(ptr_val))
    }
}

fn copy_ax_attr(el: AXUIElementRef, attr: &str) -> Option<CfOwned> {
    let key = cf_string(attr)?;
    let mut out: CFTypeRef = ptr::null();
    let err = unsafe { AXUIElementCopyAttributeValue(el, key.as_ptr(), &mut out) };
    if err == K_AX_ERROR_SUCCESS && !out.is_null() {
        Some(CfOwned(out))
    } else {
        None
    }
}

fn cf_to_string(val: &CfOwned) -> Option<String> {
    unsafe {
        if CFGetTypeID(val.as_ptr()) != CFStringGetTypeID() {
            return None;
        }
        let mut buf = vec![0u8; 512];
        if CFStringGetCString(
            val.as_ptr(),
            buf.as_mut_ptr() as *mut c_char,
            buf.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
        ) != 0
        {
            let c = CStr::from_ptr(buf.as_ptr() as *const c_char);
            Some(c.to_string_lossy().into_owned())
        } else {
            None
        }
    }
}

fn get_ax_string(el: AXUIElementRef, attr: &str) -> Option<String> {
    let val = copy_ax_attr(el, attr)?;
    cf_to_string(&val)
}

fn get_ax_bool(el: AXUIElementRef, attr: &str) -> Option<bool> {
    let val = copy_ax_attr(el, attr)?;
    unsafe {
        if CFGetTypeID(val.as_ptr()) == CFBooleanGetTypeID() {
            Some(CFBooleanGetValue(val.as_ptr()) != 0)
        } else {
            None
        }
    }
}

fn get_ax_rect(el: AXUIElementRef) -> Option<(i32, i32, i32, i32)> {
    let pos_val = copy_ax_attr(el, "AXPosition")?;
    let size_val = copy_ax_attr(el, "AXSize")?;

    unsafe {
        if CFGetTypeID(pos_val.as_ptr()) != AXValueGetTypeID()
            || CFGetTypeID(size_val.as_ptr()) != AXValueGetTypeID()
        {
            return None;
        }
        let mut pt = CGPoint::default();
        let mut sz = CGSize::default();
        let ok1 = AXValueGetValue(
            pos_val.as_ptr(),
            K_AX_VALUE_CGPOINT_TYPE,
            (&mut pt as *mut CGPoint).cast::<c_void>(),
        );
        let ok2 = AXValueGetValue(
            size_val.as_ptr(),
            K_AX_VALUE_CGSIZE_TYPE,
            (&mut sz as *mut CGSize).cast::<c_void>(),
        );
        if ok1 != 0 && ok2 != 0 && sz.width > 1.0 && sz.height > 1.0 {
            let l = pt.x.round() as i32;
            let t = pt.y.round() as i32;
            let r = (pt.x + sz.width).round() as i32;
            let b = (pt.y + sz.height).round() as i32;
            Some((l, t, r, b))
        } else {
            None
        }
    }
}

fn is_interactive_role(role: &str) -> Option<&'static str> {
    match role {
        "AXImage" => Some("Image"),
        "AXWebArea" => Some("WebArea"),
        "AXScrollArea" => Some("ScrollArea"),
        "AXButton" => Some("Button"),
        "AXTextField" => Some("TextField"),
        "AXTextArea" => Some("TextArea"),
        "AXSearchField" => Some("SearchField"),
        "AXComboBox" => Some("ComboBox"),
        "AXCheckBox" => Some("CheckBox"),
        "AXRadioButton" => Some("RadioButton"),
        "AXMenuItem" => Some("MenuItem"),
        "AXMenuButton" => Some("MenuButton"),
        "AXPopUpButton" => Some("PopUpButton"),
        "AXLink" => Some("Link"),
        "AXTab" => Some("Tab"),
        "AXSlider" => Some("Slider"),
        "AXRow" => Some("Row"),
        _ => None,
    }
}

pub fn read_ui_tree(bounds: &MonitorBounds) -> UiTreeSnapshot {
    let started = Instant::now();
    let deadline = Duration::from_millis(LOOP_DEADLINE_MS);
    let trusted = unsafe { AXIsProcessTrusted() != 0 };
    if !trusted {
        return UiTreeSnapshot {
            app_id: None,
            window_title: String::new(),
            platform: "macos-ax".to_string(),
            elements: Vec::new(),
            capture_ms: started.elapsed().as_millis() as u64,
            permission_warning: Some(
                "Grant Accessibility permission to OpenDive in System Settings > Privacy & Security > Accessibility."
                    .to_string(),
            ),
        };
    }

    let sys_raw = unsafe { AXUIElementCreateSystemWide() };
    if sys_raw.is_null() {
        return UiTreeSnapshot {
            app_id: None,
            window_title: String::new(),
            platform: "macos-ax".to_string(),
            elements: Vec::new(),
            capture_ms: started.elapsed().as_millis() as u64,
            permission_warning: None,
        };
    }
    let sys = CfOwned(sys_raw);

    let focused_app = match copy_ax_attr(sys.as_ptr(), "AXFocusedApplication") {
        Some(app) => app,
        None => {
            return UiTreeSnapshot {
                app_id: None,
                window_title: String::new(),
                platform: "macos-ax".to_string(),
                elements: Vec::new(),
                capture_ms: started.elapsed().as_millis() as u64,
                permission_warning: None,
            };
        }
    };

    let app_id =
        get_ax_string(focused_app.as_ptr(), "AXTitle").filter(|name| !name.trim().is_empty());
    let focused_win = copy_ax_attr(focused_app.as_ptr(), "AXFocusedWindow").unwrap_or(focused_app);
    let window_title =
        redact_sensitive_text(&get_ax_string(focused_win.as_ptr(), "AXTitle").unwrap_or_default());

    let mut elements = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back((focused_win, 0usize));
    let mut visited = 0usize;

    while let Some((node, depth)) = queue.pop_front() {
        if visited >= MAX_NODES_VISITED
            || elements.len() >= MAX_COLLECTED
            || started.elapsed() >= deadline
        {
            break;
        }
        visited += 1;

        if depth > 0 {
            if let Some(role_raw) = get_ax_string(node.as_ptr(), "AXRole") {
                if role_raw == "AXSecureTextField" {
                    continue;
                }
                if let Some(role) = is_interactive_role(&role_raw) {
                    if let Some((l, t, r, b)) = get_ax_rect(node.as_ptr()) {
                        let cx = l + (r - l) / 2;
                        let cy = t + (b - t) / 2;
                        if point_in_bounds(cx, cy, bounds) {
                            let raw_name = get_ax_string(node.as_ptr(), "AXTitle")
                                .filter(|s| !s.trim().is_empty())
                                .or_else(|| get_ax_string(node.as_ptr(), "AXDescription"))
                                .or_else(|| get_ax_string(node.as_ptr(), "AXPlaceholderValue"))
                                .unwrap_or_default()
                                .trim()
                                .to_string();
                            let name = redact_sensitive_text(&raw_name);

                            if !name.is_empty()
                                || matches!(
                                    role_raw.as_str(),
                                    "AXTextField"
                                        | "AXTextArea"
                                        | "AXSearchField"
                                        | "AXWebArea"
                                        | "AXScrollArea"
                                )
                            {
                                let (x, y, w, h) = rect_to_normalized(l, t, r, b, bounds);
                                let enabled =
                                    get_ax_bool(node.as_ptr(), "AXEnabled").unwrap_or(true);
                                let focused =
                                    get_ax_bool(node.as_ptr(), "AXFocused").unwrap_or(false);
                                elements.push(UiElementSummary {
                                    id: elements.len(),
                                    role: role.to_string(),
                                    name,
                                    x,
                                    y,
                                    w,
                                    h,
                                    enabled,
                                    focused,
                                });
                            }
                        }
                    }
                }
            }
        }

        if depth < MAX_DEPTH && started.elapsed() < deadline {
            if let Some(children) = copy_ax_attr(node.as_ptr(), "AXChildren") {
                unsafe {
                    if CFGetTypeID(children.as_ptr()) == CFArrayGetTypeID() {
                        let count = CFArrayGetCount(children.as_ptr()).min(45);
                        for idx in 0..count {
                            let child_ptr = CFArrayGetValueAtIndex(children.as_ptr(), idx);
                            if !child_ptr.is_null()
                                && CFGetTypeID(child_ptr) == AXUIElementGetTypeID()
                            {
                                if let Some(owned) = CfOwned::retain(child_ptr) {
                                    queue.push_back((owned, depth + 1));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    UiTreeSnapshot {
        app_id,
        window_title,
        platform: "macos-ax".to_string(),
        elements,
        capture_ms: started.elapsed().as_millis() as u64,
        permission_warning: None,
    }
}

pub fn focused_window_center() -> Option<(i32, i32)> {
    if unsafe { AXIsProcessTrusted() == 0 } {
        return None;
    }
    let sys_raw = unsafe { AXUIElementCreateSystemWide() };
    if sys_raw.is_null() {
        return None;
    }
    let sys = CfOwned(sys_raw);
    let app = copy_ax_attr(sys.as_ptr(), "AXFocusedApplication")?;
    let win = copy_ax_attr(app.as_ptr(), "AXFocusedWindow").unwrap_or(app);
    let (l, t, r, b) = get_ax_rect(win.as_ptr())?;
    Some((l + (r - l) / 2, t + (b - t) / 2))
}
