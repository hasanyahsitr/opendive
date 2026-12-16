use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::keys::{parse_canonical_key, CanonicalKey};
use crate::schema::{AgentAction, AgentTurnResponse};
use crate::ui_tree::UiElementSummary;

const RISKY_TOKENS: &[&str] = &[
    "send",
    "delete",
    "remove",
    "pay",
    "purchase",
    "buy",
    "checkout",
    "submit",
    "format",
    "erase",
    "wipe",
    "destroy",
    "uninstall",
    "transfer",
    "publish",
    "shutdown",
    "restart",
    "gönder",
    "sil",
    "kaldır",
    "öde",
    "formatla",
    "biçimlendir",
    "havale",
    "yayınla",
    "ödeme",
    "gönderin",
    "paylaş",
    "share",
    "password",
    "şifre",
    "parola",
    "unlock",
    "overwrite",
    "reset",
    "sıfırla",
];

const RISKY_PHRASES: &[&str] = &[
    "satın al",
    "place order",
    "confirm order",
    "rm -rf",
    "del /f",
    "drop table",
    "drop database",
];

const SHELL_COMMAND_PATTERNS: &[&str] = &[
    "cmd.exe",
    "cmd /c",
    "cmd /k",
    "powershell",
    "pwsh",
    "wt.exe",
    "iterm",
    "osascript",
    "bash -c",
    "zsh -c",
    "sh -c",
    "curl ",
    "wget ",
    "irm ",
    "iex ",
    "invoke-expression",
    "invoke-webrequest",
    "start-process",
    "remove-item",
    "regedit",
    "reg add",
    "reg delete",
    "taskkill",
    "shutdown",
    "reboot",
    "diskpart",
    "mkfs",
    "dd if=",
    "sudo ",
    "chmod ",
    "chown ",
    "rm -rf",
    "rm -r",
    "del /f",
    "del /q",
    "rmdir /s",
    "certutil",
    "bitsadmin",
    "mshta",
    "rundll32",
    "msiexec",
    "python -c",
    "node -e",
];

const SENSITIVE_WINDOW_TITLES: &[&str] = &[
    "command prompt",
    "cmd.exe",
    "powershell",
    "windows terminal",
    "terminal",
    "iterm",
    "konsole",
    "bash",
    "zsh",
    "çalıştır",
    "1password",
    "bitwarden",
    "keepass",
    "keychain access",
    "lastpass",
    "registry editor",
    "kayıt defteri düzenleyicisi",
    "user account control",
    "kullanıcı hesabı denetimi",
    "dashlane",
];

const SAFE_SEARCH_HINTS: &[&str] = &[
    "search", "find", "filter", "address", "url", "ara", "arama", "filtre", "adres",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SafetyEvaluation {
    pub blocked: bool,
    pub reasons: Vec<String>,
    pub matched_keywords: Vec<String>,
}

fn normalize_text(input: &str) -> String {
    let pre = input.replace('İ', "i");
    pre.to_lowercase().replace('\u{307}', "")
}

fn tokenize_words(normalized: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in normalized.chars() {
        if ch.is_alphanumeric() {
            cur.push(ch);
        } else if !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

pub(crate) fn empty_approval(turn: &AgentTurnResponse) -> bool {
    (turn.requires_confirmation
        || turn
            .actions
            .iter()
            .any(|a| matches!(a, AgentAction::AskConfirm { .. })))
        && !turn.actions.iter().any(AgentAction::is_os_input)
}

#[test]
fn approval_without_a_bound_action_gets_no_permission() {
    let parse = crate::schema::parse_agent_response;
    let mut turn = parse(r#"{"actions":[{"type":"ask_confirm","message":"OK?"}]}"#).unwrap();
    assert!(empty_approval(&turn));
    turn.actions.push(AgentAction::ClipboardRead);
    assert!(!empty_approval(&turn));
    assert!(evaluate_turn(&turn, &[], "Window", false, false).blocked);
}

/// The user's goal (never screen contents or a model's rationale) determines
/// whether proposing a shell command makes sense. Explicit commands still
/// require the ordinary safety evaluation and individual approval.
pub(crate) fn unsolicited_shell(goal: &str, actions: &[AgentAction]) -> bool {
    if !actions
        .iter()
        .any(|a| matches!(a, AgentAction::RunShell { .. }))
    {
        return false;
    }
    let tokens = tokenize_words(&normalize_text(goal));
    let has = |words: &[&str]| tokens.iter().any(|word| words.contains(&word.as_str()));
    if has(&[
        "never",
        "not",
        "without",
        "çalıştırma",
        "kullanma",
        "kullanmadan",
        "istemiyorum",
        "yürütme",
    ]) {
        return true;
    }
    let command = has(&[
        "powershell",
        "terminal",
        "terminalde",
        "komut",
        "komutu",
        "komutunu",
        "komutları",
        "cmd",
        "shell",
        "bash",
        "command",
        "commands",
        "script",
        "betiği",
    ]);
    let run = has(&[
        "run",
        "execute",
        "çalıştır",
        "calistir",
        "yürüt",
        "işlet",
        "kullan",
        "use",
    ]);
    !(command && run)
}

#[test]
fn normal_goals_do_not_offer_shell_even_if_the_planner_suggests_it() {
    let plan = crate::schema::parse_agent_response(
        r#"{"actions":[{"type":"run_shell","command":"echo test"}]}"#,
    )
    .unwrap();
    for goal in [
        "CapCut aç",
        "Proje oluştur",
        "ChatGPT ekranını oku",
        "PowerShell kullanmadan Canva aç",
        "do not run a command",
    ] {
        assert!(unsolicited_shell(goal, &plan.actions));
    }
    for goal in ["PowerShell komutunu çalıştır", "Run a shell command"] {
        assert!(!unsolicited_shell(goal, &plan.actions));
        assert!(evaluate_turn(&plan, &[], "ChatGPT", false, false).blocked);
    }
    assert!(!unsolicited_shell(
        "CapCut aç",
        &[AgentAction::LaunchApp {
            app: "capcut".into()
        }]
    ));
}

fn scan_text_for_risks(text: &str, matches: &mut BTreeSet<String>) {
    if text.trim().is_empty() {
        return;
    }
    let norm = normalize_text(text);
    let words = tokenize_words(&norm);

    for &kw in RISKY_TOKENS {
        if words.iter().any(|w| w == kw) {
            matches.insert(kw.to_string());
        }
    }

    if [
        r"\windows\system32",
        r"\windows\syswow64",
        "%systemroot%",
        "/etc/",
        "/system/library/",
    ]
    .iter()
    .any(|path| norm.contains(path))
    {
        matches.insert("system_file".into());
    }
    let collapsed = words.join(" ");
    for &phrase in RISKY_PHRASES {
        if norm.contains(phrase) || collapsed.contains(phrase) {
            matches.insert(phrase.to_string());
        }
    }
}

fn scan_for_shell_commands(text: &str, reasons: &mut Vec<String>, matched: &mut BTreeSet<String>) {
    let norm = normalize_text(text);
    for &pat in SHELL_COMMAND_PATTERNS {
        if norm.contains(pat) {
            let tag = pat.trim().to_string();
            matched.insert(tag.clone());
            reasons.push(format!("Shell or system command pattern detected: {tag}"));
            break;
        }
    }
    // Also catch standalone "terminal" token in TypeText (e.g. launching Terminal via Spotlight)
    let words = tokenize_words(&norm);
    for w in ["terminal", "powershell", "cmd", "iterm", "pwsh", "regedit"] {
        if words.iter().any(|tok| tok == w) {
            matched.insert(w.to_string());
            reasons.push(format!("System shell target detected: {w}"));
            break;
        }
    }
}

fn evaluate_hotkey(keys: &[String]) -> Option<(String, String)> {
    let mut parsed = Vec::with_capacity(keys.len());
    for raw in keys {
        match parse_canonical_key(raw) {
            Ok(k) => parsed.push(k),
            Err(_) => {
                return Some((
                    raw.to_lowercase(),
                    format!("Unrecognized key in hotkey (fail-closed): {raw}"),
                ));
            }
        }
    }

    let has = |target: CanonicalKey| parsed.contains(&target);

    if has(CanonicalKey::Meta) && has(CanonicalKey::Char('r')) {
        return Some((
            "win+r".to_string(),
            "Run dialog shortcut (Win/Meta+R) requires confirmation".to_string(),
        ));
    }
    if has(CanonicalKey::Meta) && has(CanonicalKey::Char('x')) {
        return Some((
            "win+x".to_string(),
            "System menu shortcut (Win/Meta+X) requires confirmation".to_string(),
        ));
    }
    if has(CanonicalKey::Meta) && has(CanonicalKey::Char('q')) {
        return Some((
            "cmd+q".to_string(),
            "Application quit shortcut (Cmd/Meta+Q) requires confirmation".to_string(),
        ));
    }
    if has(CanonicalKey::Meta) && has(CanonicalKey::Space) {
        return Some((
            "meta+space".to_string(),
            "System launcher shortcut (Cmd/Meta+Space) requires confirmation".to_string(),
        ));
    }
    if has(CanonicalKey::Alt) && has(CanonicalKey::F(4)) {
        return Some((
            "alt+f4".to_string(),
            "Close window shortcut (Alt+F4) requires confirmation".to_string(),
        ));
    }
    if has(CanonicalKey::Alt) && has(CanonicalKey::F(2)) {
        return Some((
            "alt+f2".to_string(),
            "Command launcher shortcut (Alt+F2) requires confirmation".to_string(),
        ));
    }
    if has(CanonicalKey::Shift) && has(CanonicalKey::Delete) {
        return Some((
            "shift+delete".to_string(),
            "Permanent delete shortcut (Shift+Delete) requires confirmation".to_string(),
        ));
    }
    if has(CanonicalKey::Control) && has(CanonicalKey::Alt) && has(CanonicalKey::Delete) {
        return Some((
            "ctrl+alt+delete".to_string(),
            "Security attention shortcut (Ctrl+Alt+Delete) requires confirmation".to_string(),
        ));
    }
    if has(CanonicalKey::Control) && has(CanonicalKey::Shift) && has(CanonicalKey::Escape) {
        return Some((
            "ctrl+shift+escape".to_string(),
            "Task Manager shortcut (Ctrl+Shift+Escape) requires confirmation".to_string(),
        ));
    }
    if has(CanonicalKey::Control) && has(CanonicalKey::Alt) && has(CanonicalKey::Char('t')) {
        return Some((
            "ctrl+alt+t".to_string(),
            "Terminal launch shortcut (Ctrl+Alt+T) requires confirmation".to_string(),
        ));
    }
    if (has(CanonicalKey::Control) || has(CanonicalKey::Meta)) && has(CanonicalKey::Return) {
        return Some((
            "ctrl/cmd+enter".to_string(),
            "Send/submit chord (Ctrl/Cmd+Enter) requires confirmation".to_string(),
        ));
    }

    None
}

fn is_near_ui_element(x: u16, y: u16, el: &UiElementSummary) -> bool {
    let dx = (x as i32 - el.x as i32).abs();
    let dy = (y as i32 - el.y as i32).abs();
    let half_w = (el.w as i32 / 2).max(35);
    let half_h = (el.h as i32 / 2).max(25);
    (dx <= half_w && dy <= half_h) || (dx <= 45 && dy <= 45)
}

fn is_safe_search_context(
    last_click_label: Option<&str>,
    last_click_coords: Option<(u16, u16)>,
    ui_elements: &[UiElementSummary],
) -> bool {
    if let Some(lbl) = last_click_label {
        let norm = normalize_text(lbl);
        if tokenize_words(&norm)
            .iter()
            .any(|w| SAFE_SEARCH_HINTS.contains(&w.as_str()))
        {
            return true;
        }
    }
    if let Some((cx, cy)) = last_click_coords {
        for el in ui_elements {
            if is_near_ui_element(cx, cy, el) {
                let norm = normalize_text(&el.name);
                if tokenize_words(&norm)
                    .iter()
                    .any(|w| SAFE_SEARCH_HINTS.contains(&w.as_str()))
                {
                    return true;
                }
            }
        }
    }
    false
}

fn is_sensitive_window(title: &str) -> bool {
    let norm = normalize_text(title);
    if norm.is_empty() {
        return false;
    }
    if SENSITIVE_WINDOW_TITLES.iter().any(|s| norm.contains(s)) {
        return true;
    }
    let words = tokenize_words(&norm);
    words.iter().any(|w| w == "run" || w == "cmd")
}

/// Evaluates whether the AI turn response contains sensitive, shell, or state-changing
/// operations that must pause for explicit 1-click user confirmation.
#[cfg(test)]
pub fn evaluate_safety(
    response: &AgentTurnResponse,
    ui_elements: &[UiElementSummary],
    active_window_title: &str,
) -> SafetyEvaluation {
    evaluate_turn(response, ui_elements, active_window_title, true, false)
}

pub fn evaluate_turn(
    response: &AgentTurnResponse,
    ui_elements: &[UiElementSummary],
    active_window_title: &str,
    review_submissions: bool,
    review_choice: bool,
) -> SafetyEvaluation {
    let mut reasons = Vec::new();
    let mut matched = BTreeSet::new();
    // The fast model ranks ambiguous options. It cannot approve its own choice.
    if review_choice {
        matched.insert("uncertain_target".into());
    }
    if response.requires_confirmation {
        if let Some(reason) = &response.confirmation_reason {
            scan_text_for_risks(reason, &mut matched);
            scan_for_shell_commands(reason, &mut reasons, &mut matched);
        }
        if response.actions.is_empty() {
            matched.insert("ask_confirm".into());
        }
    }

    let has_os_input = response.actions.iter().any(|a| a.is_os_input());
    if has_os_input && is_sensitive_window(active_window_title) {
        matched.insert("sensitive_window".to_string());
        reasons.push(format!(
            "OS input targeting sensitive/shell window (\"{active_window_title}\") requires confirmation"
        ));
    }

    let mut focus_changed_in_batch = false;
    let focused_search = ui_elements.iter().any(|el| {
        el.focused
            && el.enabled
            && matches!(
                el.role.to_ascii_lowercase().as_str(),
                "edit" | "textbox" | "axtextfield" | "axsearchfield" | "searchbox"
            )
            && is_safe_search_context(Some(&el.name), None, &[])
    });
    let mut last_click_label: Option<&str> = None;
    let mut last_click_coords: Option<(u16, u16)> = None;

    for action in &response.actions {
        match action {
            AgentAction::AskConfirm { message, reason } => {
                let text = reason
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        if message.trim().is_empty() {
                            None
                        } else {
                            Some(message.as_str())
                        }
                    })
                    .unwrap_or("AskConfirm action requested");
                reasons.push(text.to_string());
                matched.insert("ask_confirm".to_string());
            }
            AgentAction::Click { x, y, label, .. }
            | AgentAction::DoubleClick { x, y, label }
            | AgentAction::RightClick { x, y, label } => {
                focus_changed_in_batch = true;
                last_click_label = label.as_deref();
                last_click_coords = Some((*x, *y));
                if let Some(lbl) = label {
                    scan_text_for_risks(lbl, &mut matched);
                }
                for el in ui_elements {
                    if is_near_ui_element(*x, *y, el) {
                        scan_text_for_risks(&el.name, &mut matched);
                    }
                }
            }
            AgentAction::DragDrop {
                from_x,
                from_y,
                to_x,
                to_y,
                label,
            } => {
                focus_changed_in_batch = true;
                last_click_label = label.as_deref();
                last_click_coords = Some((*to_x, *to_y));
                if let Some(lbl) = label {
                    scan_text_for_risks(lbl, &mut matched);
                }
                for el in ui_elements {
                    if is_near_ui_element(*from_x, *from_y, el)
                        || is_near_ui_element(*to_x, *to_y, el)
                    {
                        scan_text_for_risks(&el.name, &mut matched);
                    }
                }
            }
            AgentAction::TypeText { text, submit } => {
                scan_text_for_risks(text, &mut matched);
                scan_for_shell_commands(text, &mut reasons, &mut matched);
                let search = if focus_changed_in_batch {
                    is_safe_search_context(last_click_label, last_click_coords, ui_elements)
                } else {
                    focused_search
                };
                if *submit
                    && !search
                    && (focus_changed_in_batch
                        || review_submissions
                        || response.requires_confirmation)
                {
                    matched.insert("unverified_submit".to_string());
                    reasons.push(
                        "Submitting text after UI state change requires confirmation".to_string(),
                    );
                }
            }
            AgentAction::Hotkey { keys } => {
                if let Some((tag, msg)) = evaluate_hotkey(keys) {
                    reasons.push(msg);
                    matched.insert(tag);
                }
                if focus_changed_in_batch
                    && keys
                        .iter()
                        .any(|k| matches!(parse_canonical_key(k), Ok(CanonicalKey::Return)))
                    && !is_safe_search_context(last_click_label, last_click_coords, ui_elements)
                {
                    matched.insert("unverified_submit".to_string());
                    reasons.push(
                        "Pressing Enter after UI state change requires confirmation".to_string(),
                    );
                }
                focus_changed_in_batch = true;
                last_click_label = None;
                last_click_coords = None;
            }
            AgentAction::OpenUrl { url } => {
                if let Err(err) = crate::platform_win::validate_safe_open_url(url) {
                    matched.insert("unsafe_url".to_string());
                    reasons.push(err);
                }
            }
            AgentAction::LaunchApp { app } => {
                if let Err(err) = crate::platform_win::validate_safe_app_name(app) {
                    matched.insert("unsafe_app".to_string());
                    reasons.push(err);
                } else {
                    scan_for_shell_commands(app, &mut reasons, &mut matched);
                }
            }
            AgentAction::DragPath { points, label } => {
                focus_changed_in_batch = true;
                last_click_label = label.as_deref();
                last_click_coords = points.last().map(|p| (p.x, p.y));
                if let Some(lbl) = label {
                    scan_text_for_risks(lbl, &mut matched);
                }
                if let (Some(first), Some(last)) = (points.first(), points.last()) {
                    for el in ui_elements {
                        if is_near_ui_element(first.x, first.y, el)
                            || is_near_ui_element(last.x, last.y, el)
                        {
                            scan_text_for_risks(&el.name, &mut matched);
                        }
                    }
                }
            }
            AgentAction::ClickElement { id, .. } => {
                focus_changed_in_batch = true;
                if let Some(el) = ui_elements.iter().find(|e| e.id == *id) {
                    last_click_label = Some(el.name.as_str());
                    last_click_coords = Some((el.x, el.y));
                    scan_text_for_risks(&el.name, &mut matched);
                }
            }
            // The executor requires a verified Paint process and a fresh blank region.
            AgentAction::DrawClock { .. } => {}
            AgentAction::RunShell { .. } => {
                matched.insert("run_shell".to_string());
                reasons.push("Direct shell command execution requires confirmation".to_string());
            }
            AgentAction::ManageWindow { op, title, .. } => {
                if op.trim().eq_ignore_ascii_case("close") {
                    matched.insert("close_window".to_string());
                    let label = title.as_deref().unwrap_or("active window");
                    reasons.push(format!("Closing window \"{label}\" requires confirmation"));
                }
            }
            AgentAction::SystemControl { command, .. }
                if matches!(
                    command.as_str(),
                    "volume_up"
                        | "volume_down"
                        | "volume_mute"
                        | "volume_set"
                        | "media_play_pause"
                        | "media_next"
                        | "media_prev"
                        | "brightness_set"
                ) => {}
            AgentAction::SystemQuery { .. }
            | AgentAction::SystemControl { .. }
            | AgentAction::ClipboardRead
            | AgentAction::ClipboardWrite { .. } => {
                matched.insert(action.action_type_name().into());
                reasons.push(format!(
                    "Permission required: {}",
                    action.action_type_name()
                ));
            }
            AgentAction::Move { .. }
            | AgentAction::Scroll { .. }
            | AgentAction::Wait { .. }
            | AgentAction::SwitchMonitor { .. }
            | AgentAction::FocusWindow { .. }
            | AgentAction::SetOverlayStyle { .. } => {}
        }
    }

    if has_os_input {
        scan_text_for_risks(&response.thought, &mut matched);
        scan_text_for_risks(&response.overlay_text, &mut matched);
        for ann in &response.annotations {
            if let Some(lbl) = &ann.label {
                scan_text_for_risks(lbl, &mut matched);
            }
        }
    }

    if response.requires_confirmation
        && response.actions.iter().any(|a| {
            !matches!(
                a,
                AgentAction::LaunchApp { .. }
                    | AgentAction::OpenUrl { .. }
                    | AgentAction::FocusWindow { .. }
                    | AgentAction::Wait { .. }
                    | AgentAction::Move { .. }
                    | AgentAction::Scroll { .. }
                    | AgentAction::DrawClock { .. }
                    | AgentAction::Click { .. }
                    | AgentAction::ClickElement { .. }
                    | AgentAction::DoubleClick { .. }
                    | AgentAction::RightClick { .. }
                    | AgentAction::TypeText { .. }
                    | AgentAction::DragPath { .. }
                    | AgentAction::DragDrop { .. }
                    | AgentAction::SetOverlayStyle { .. }
                    | AgentAction::SwitchMonitor { .. }
                    | AgentAction::SystemControl { .. }
                    | AgentAction::ManageWindow { .. }
            )
        })
    {
        matched.insert("confirm".into());
    }
    let matched_keywords: Vec<String> = matched.into_iter().collect();
    if !matched_keywords.is_empty() && reasons.is_empty() {
        reasons.push(format!(
            "Sensitive action keyword(s) detected: {}",
            matched_keywords.join(", ")
        ));
    }

    SafetyEvaluation {
        blocked: !reasons.is_empty(),
        reasons,
        matched_keywords,
    }
}

/// Only local, human-readable descriptions cross into the approval window.
/// Never pass arbitrary model prose, submitted text or a shell payload.
pub fn approval_summary(e: &SafetyEvaluation, tr: bool) -> Vec<String> {
    let mut lines = Vec::new();
    for tag in &e.matched_keywords {
        let (turkish, english) = match tag.as_str() {
            "run_shell" => (
                "Bir sistem komutu çalıştırılacak. Dosyalar veya ayarlar değişebilir.",
                "A system command could change files or settings.",
            ),
            "system_query" => (
                "Dosya veya cihaz bilgileri okunup modele gönderilebilir.",
                "File or device information may be shared with the model.",
            ),
            "clipboard_read" => (
                "Pano içeriği modele gönderilebilir.",
                "Clipboard contents may be shared with the model.",
            ),
            "clipboard_write" => (
                "Panodaki içerik değiştirilecek.",
                "Replace the clipboard contents?",
            ),
            "system_control" | "system_file" => (
                "Sistem dosyaları veya ayarları etkilenebilir.",
                "System files or settings may be affected.",
            ),
            "password" | "parola" | "şifre" | "unlock" => (
                "Bu işlem parola veya hesap erişimini etkileyebilir.",
                "This could affect a password or account access.",
            ),
            "sensitive_window" => (
                "Bu pencere hassas bilgiler veya sistem komutları içerebilir.",
                "This window may contain private data or system commands.",
            ),
            "uncertain_target" => (
                "Seçilen düğme tam eşleşmiyor. Tıklansın mı?",
                "The selected control is a partial match. Click it?",
            ),
            "close_window" | "alt+f4" | "cmd+q" => (
                "Pencere kapatılacak. Kaydedilmemiş değişiklikler kaybolabilir.",
                "Closing this window may lose unsaved changes.",
            ),
            "delete" | "remove" | "erase" | "wipe" | "sil" | "kaldır" | "shift+delete"
            | "uninstall" | "overwrite" | "format" => (
                "Bu işlem veri kaybına yol açabilir.",
                "This could remove or overwrite data.",
            ),
            "pay" | "öde" | "ödeme" | "purchase" | "buy" | "checkout" | "satın al" | "transfer"
            | "havale" => (
                "Bu işlem ödeme veya para transferi başlatabilir.",
                "This could initiate a payment or transfer.",
            ),
            "unverified_submit" | "send" | "gönder" | "submit" | "ctrl/cmd+enter" | "publish"
            | "yayınla" | "share" | "paylaş" => (
                "Metin gönderilebilir veya paylaşılabilir.",
                "This could send or publish information.",
            ),
            _ => continue,
        };
        let line = if tr { turkish } else { english }.to_owned();
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    if lines.is_empty() {
        lines.push(
            if tr {
                "Bu işlem hassas olabilir. Devam edilsin mi?"
            } else {
                "This action may be sensitive. Continue?"
            }
            .into(),
        );
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{Annotation, AnnotationType, OverlayStyle};

    fn base_response() -> AgentTurnResponse {
        AgentTurnResponse {
            thought: String::new(),
            overlay_text: String::new(),
            overlay_style: None,
            annotations: vec![],
            actions: vec![],
            requires_confirmation: false,
            confirmation_reason: None,
            done: false,
        }
    }

    #[test]
    fn routine_search_with_default_settings_and_sensitive_exceptions() {
        let mut r = base_response();
        r.requires_confirmation = true;
        r.actions.push(AgentAction::TypeText {
            text: "paint".into(),
            submit: true,
        });
        let mut el = UiElementSummary {
            id: 1,
            role: "Edit".into(),
            name: "Arama".into(),
            x: 300,
            y: 200,
            w: 100,
            h: 24,
            enabled: true,
            focused: true,
        };
        let check = |el: &UiElementSummary, title| {
            evaluate_turn(&r, std::slice::from_ref(el), title, true, false).blocked
        };
        assert!(!check(&el, "Start"));
        assert!(check(&el, "PowerShell"));
        assert!(evaluate_turn(&r, std::slice::from_ref(&el), "Start", true, true).blocked);
        el.name = "para transferi".into();
        assert!(check(&el, "Mail"));
        el.name = "Search".into();
        el.focused = false;
        assert!(check(&el, "Browser"));
    }

    #[test]
    fn media_controls_are_routine_but_shell_and_system_paths_are_reviewed() {
        let mut r = base_response();
        r.requires_confirmation = true;
        r.actions = vec![AgentAction::SystemControl {
            command: "volume_up".into(),
            value: None,
        }];
        assert!(!evaluate_turn(&r, &[], "Desktop", true, false).blocked);
        for action in [
            AgentAction::RunShell {
                command: "powershell secret".into(),
                timeout_ms: None,
            },
            AgentAction::TypeText {
                text: r"C:\Windows\System32\secret".into(),
                submit: false,
            },
        ] {
            r.actions = vec![action];
            let e = evaluate_turn(&r, &[], "Desktop", false, false);
            assert!(e.blocked);
            for tr in [true, false] {
                let msg = approval_summary(&e, tr).join(" ");
                assert!(!msg.is_empty() && !msg.contains("secret") && !msg.contains("powershell"));
            }
        }
    }

    #[test]
    fn file_and_clipboard_access_require_explicit_permission() {
        for action in [
            AgentAction::ClipboardRead,
            AgentAction::SystemQuery {
                kind: "read_file".into(),
                arg: Some("demo".into()),
            },
        ] {
            let mut r = base_response();
            r.actions.push(action);
            assert!(evaluate_safety(&r, &[], "Desktop").blocked);
        }
    }
    #[test]
    fn test_triggers_on_risky_keywords_and_ask_confirm() {
        for kw in [
            "send", "delete", "remove", "pay", "purchase", "submit", "format",
        ] {
            let mut resp = base_response();
            resp.actions.push(AgentAction::Click {
                x: 500,
                y: 500,
                button: None,
                label: Some(format!("{kw} item")),
            });
            let eval = evaluate_safety(&resp, &[], "Chrome");
            assert!(eval.blocked, "keyword `{kw}` should block");
            assert!(eval.matched_keywords.contains(&kw.to_string()));
        }

        let mut ask = base_response();
        ask.actions.push(AgentAction::AskConfirm {
            message: "Siparişi onayla?".to_string(),
            reason: None,
        });
        assert!(evaluate_safety(&ask, &[], "Chrome").blocked);

        let mut req = base_response();
        req.requires_confirmation = true;
        assert!(evaluate_safety(&req, &[], "Chrome").blocked);
    }

    #[test]
    fn test_blocks_win_r_lshift_del_ctrl_enter_and_shells() {
        // Win+R via alias `lwin + R`
        let mut win_r = base_response();
        win_r.actions.push(AgentAction::Hotkey {
            keys: vec!["lwin".to_string(), "R".to_string()],
        });
        assert!(evaluate_safety(&win_r, &[], "Desktop").blocked);

        // lshift+del alias
        let mut lshift_del = base_response();
        lshift_del.actions.push(AgentAction::Hotkey {
            keys: vec!["lshift".to_string(), "del".to_string()],
        });
        assert!(evaluate_safety(&lshift_del, &[], "Explorer").blocked);

        // Ctrl+Enter
        let mut ctrl_enter = base_response();
        ctrl_enter.actions.push(AgentAction::Hotkey {
            keys: vec!["lctrl".to_string(), "enter".to_string()],
        });
        assert!(evaluate_safety(&ctrl_enter, &[], "Slack").blocked);

        // Shell commands in TypeText
        for cmd in ["cmd.exe /c whoami", "powershell -enc abc", "open terminal"] {
            let mut sh = base_response();
            sh.actions.push(AgentAction::TypeText {
                text: cmd.to_string(),
                submit: false,
            });
            assert!(
                evaluate_safety(&sh, &[], "Spotlight").blocked,
                "shell pattern `{cmd}` must block"
            );
        }

        // Typing inside an active terminal window
        let mut term_win = base_response();
        term_win.actions.push(AgentAction::TypeText {
            text: "ls -la".to_string(),
            submit: true,
        });
        assert!(evaluate_safety(&term_win, &[], "Windows PowerShell").blocked);
    }

    #[test]
    fn test_blocks_unverified_submit_after_click_but_allows_search_box() {
        let mut ambiguous_batch = base_response();
        ambiguous_batch.actions.push(AgentAction::Click {
            x: 400,
            y: 400,
            button: None,
            label: Some("Message field".to_string()),
        });
        ambiguous_batch.actions.push(AgentAction::TypeText {
            text: "Hello team".to_string(),
            submit: true,
        });
        assert!(evaluate_safety(&ambiguous_batch, &[], "Mail").blocked);

        let mut search_batch = base_response();
        search_batch.actions.push(AgentAction::Click {
            x: 400,
            y: 120,
            button: None,
            label: Some("Search bar".to_string()),
        });
        search_batch.actions.push(AgentAction::TypeText {
            text: "Rust docs".to_string(),
            submit: true,
        });
        assert!(!evaluate_safety(&search_batch, &[], "Browser").blocked);
    }

    #[test]
    fn test_triggers_on_turkish_keywords_and_dangerous_hotkeys() {
        let mut tr = base_response();
        tr.actions.push(AgentAction::Click {
            x: 200,
            y: 300,
            button: None,
            label: Some("Şimdi Satın Al".to_string()),
        });
        let eval = evaluate_safety(&tr, &[], "Shop");
        assert!(eval.blocked);
        assert!(eval.matched_keywords.contains(&"satın al".to_string()));

        let mut hk = base_response();
        hk.actions.push(AgentAction::Hotkey {
            keys: vec!["Alt".to_string(), "F4".to_string()],
        });
        let hk_eval = evaluate_safety(&hk, &[], "App");
        assert!(hk_eval.blocked);
        assert!(hk_eval.matched_keywords.contains(&"alt+f4".to_string()));

        let mut tr_upper = base_response();
        tr_upper.actions.push(AgentAction::Click {
            x: 100,
            y: 100,
            button: None,
            label: Some("DOSYAYI SİL".to_string()),
        });
        assert!(evaluate_safety(&tr_upper, &[], "Finder").blocked);
    }

    #[test]
    fn test_triggers_when_clicking_near_sensitive_ui_element() {
        let mut resp = base_response();
        resp.actions.push(AgentAction::Click {
            x: 820,
            y: 640,
            button: None,
            label: None,
        });
        let ui = vec![UiElementSummary {
            id: 0,
            role: "Button".to_string(),
            name: "Delete Account".to_string(),
            x: 810,
            y: 635,
            w: 110,
            h: 40,
            enabled: true,
            focused: false,
        }];
        let eval = evaluate_safety(&resp, &ui, "Account Settings");
        assert!(eval.blocked);
        assert!(eval.matched_keywords.contains(&"delete".to_string()));
    }

    #[test]
    fn test_no_false_positive_on_substrings_or_overlay_style() {
        let mut resp = base_response();
        resp.thought = "Open display information panel".to_string();
        resp.overlay_text = "Görüntü bilgisi açılıyor".to_string();
        resp.annotations.push(Annotation {
            kind: AnnotationType::Box,
            x: 300,
            y: 300,
            w: Some(120),
            h: Some(40),
            x2: None,
            y2: None,
            points: None,
            color: None,
            label: Some("Information".to_string()),
        });
        resp.actions.push(AgentAction::Click {
            x: 300,
            y: 300,
            button: None,
            label: Some("Display".to_string()),
        });
        let eval = evaluate_safety(&resp, &[], "System Settings");
        assert!(
            !eval.blocked,
            "substrings like 'display'/'information' must NOT trigger pay/format: {:?}",
            eval
        );

        let mut style_only = base_response();
        style_only.thought = "User said format text larger".to_string();
        style_only.actions.push(AgentAction::SetOverlayStyle {
            style: OverlayStyle {
                font_size: Some("xl".to_string()),
                ..Default::default()
            },
        });
        assert!(!evaluate_safety(&style_only, &[], "Terminal").blocked);
    }

    #[test]
    fn test_open_url_allows_https_and_blocks_unsafe_schemes() {
        let mut ok_resp = base_response();
        ok_resp.thought = "Open YouTube".to_string();
        ok_resp.overlay_text = "YouTube açılıyor".to_string();
        ok_resp.actions.push(AgentAction::OpenUrl {
            url: "https://www.youtube.com".to_string(),
        });
        assert!(!evaluate_safety(&ok_resp, &[], "Desktop").blocked);

        for bad_url in [
            "file:///C:/Windows/System32/cmd.exe",
            "javascript:alert(1)",
            "powershell:calc",
        ] {
            let mut bad_resp = base_response();
            bad_resp.actions.push(AgentAction::OpenUrl {
                url: bad_url.to_string(),
            });
            assert!(
                evaluate_safety(&bad_resp, &[], "Desktop").blocked,
                "unsafe open_url `{bad_url}` must block"
            );
        }
    }

    #[test]
    fn test_launch_app_allows_paint_and_blocks_shells() {
        for safe_app in ["paint", "notepad", "calc", "chrome"] {
            let mut ok_resp = base_response();
            ok_resp.thought = "Open app".to_string();
            ok_resp.overlay_text = "Uygulama açılıyor".to_string();
            ok_resp.actions.push(AgentAction::LaunchApp {
                app: safe_app.to_string(),
            });
            assert!(
                !evaluate_safety(&ok_resp, &[], "Desktop").blocked,
                "safe launch_app `{safe_app}` should not block"
            );
        }

        for unsafe_app in [
            "cmd.exe /c whoami",
            "powershell",
            "paint && calc",
            "../cmd.exe",
        ] {
            let mut bad_resp = base_response();
            bad_resp.actions.push(AgentAction::LaunchApp {
                app: unsafe_app.to_string(),
            });
            assert!(
                evaluate_safety(&bad_resp, &[], "Desktop").blocked,
                "unsafe launch_app `{unsafe_app}` must block"
            );
        }
    }
}
