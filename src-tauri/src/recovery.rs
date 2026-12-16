//! Per-task recovery. A proposal rejected before dispatch and a dispatched
//! action with no visible response have different retry rules.
use crate::{
    feedback::{Effect, Interaction},
    keys::{parse_canonical_key, CanonicalKey},
    schema::AgentAction,
    ui_tree::{UiElementSummary, UiTreeSnapshot},
};

fn same_window(a: &UiTreeSnapshot, b: &UiTreeSnapshot) -> bool {
    a.app_id.as_ref().is_some_and(|s| !s.is_empty())
        && a.app_id == b.app_id
        && a.platform == b.platform
        && !a.window_title.trim().is_empty()
        && a.window_title == b.window_title
        && !a.window_title.contains("[REDACTED]")
        && !a.window_title.ends_with('…')
        && a.permission_warning.is_none()
        && b.permission_warning.is_none()
}

fn unique_match<'a>(
    ui: &'a UiTreeSnapshot,
    reference: &UiElementSummary,
) -> Option<&'a UiElementSummary> {
    let mut matches = ui
        .elements
        .iter()
        .filter(|e| e.name == reference.name && e.role == reference.role);
    let first = matches.next()?;
    (matches.next().is_none() && crate::decide::eligible(first) && !first.name.ends_with('…'))
        .then_some(first)
}

// Reacquire a unique control only before any click was sent. Numeric tree
// indexes are ephemeral. Never move a prior approval to a different target.
pub fn relocate(old: &UiTreeSnapshot, fresh: &UiTreeSnapshot, id: usize) -> Option<usize> {
    if !same_window(old, fresh) {
        return None;
    }
    let before = old.elements.iter().find(|e| e.id == id)?;
    unique_match(old, before)?;
    let after = unique_match(fresh, before)?;
    Some(after.id)
}

pub fn focused_document(ui: &UiTreeSnapshot) -> Option<&UiElementSummary> {
    if !same_window(ui, ui) {
        return None;
    }
    let mut focus = ui.elements.iter().filter(|e| e.focused);
    let el = focus.next()?;
    (focus.next().is_none()
        && el.enabled
        && el.w >= 200
        && el.h >= 200
        && matches!(el.role.as_str(), "WebArea" | "Document" | "ScrollArea"))
    .then_some(el)
}

pub fn same_document(before: &UiTreeSnapshot, after: &UiTreeSnapshot) -> bool {
    same_window(before, after)
        && focused_document(before).is_some_and(|a| focused_document(after).is_some_and(|b| a == b))
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Page {
    Up,
    Down,
}
impl Page {
    pub fn for_wheel(actions: &[AgentAction], ui: &UiTreeSnapshot) -> Option<Self> {
        focused_document(ui)?;
        match actions {
            [AgentAction::Scroll {
                x: None,
                y: None,
                dx: 0,
                dy: 3,
            }] => Some(Self::Down),
            [AgentAction::Scroll {
                x: None,
                y: None,
                dx: 0,
                dy: -3,
            }] => Some(Self::Up),
            _ => None,
        }
    }
    pub fn kind(self) -> Interaction {
        match self {
            Self::Up => Interaction::PageUp,
            Self::Down => Interaction::PageDown,
        }
    }
    pub fn action(self) -> AgentAction {
        AgentAction::Hotkey {
            keys: vec![match self {
                Self::Up => "pageup",
                Self::Down => "pagedown",
            }
            .into()],
        }
    }
}

fn clicked<'a>(
    action: &AgentAction,
    ui: &'a UiTreeSnapshot,
) -> Option<(u16, u16, Option<&'a UiElementSummary>)> {
    use AgentAction::*;
    match action {
        ClickElement { id, .. } => ui
            .elements
            .iter()
            .find(|e| e.id == *id)
            .map(|e| (e.x, e.y, Some(e))),
        Click { x, y, .. } | DoubleClick { x, y, .. } | RightClick { x, y, .. } => {
            let el = ui
                .elements
                .iter()
                .filter(|e| {
                    crate::decide::eligible(e)
                        && e.x.abs_diff(*x) <= e.w / 2
                        && e.y.abs_diff(*y) <= e.h / 2
                })
                .min_by_key(|e| u32::from(e.w) * u32::from(e.h));
            Some((*x, *y, el))
        }
        _ => None,
    }
}

pub fn click_point(actions: &[AgentAction], ui: &UiTreeSnapshot) -> Option<(u16, u16)> {
    let [one] = actions else { return None };
    clicked(one, ui).map(|(x, y, _)| (x, y))
}

fn submitted(a: &AgentAction) -> bool {
    matches!(a, AgentAction::TypeText { submit: true, .. })
        || matches!(a,AgentAction::Hotkey{keys} if keys.iter().any(|key|matches!(parse_canonical_key(key),Ok(CanonicalKey::Return))))
}

// These values live only until the task ends or the user redirects it.
#[derive(Default)]
pub struct Recovery {
    previous: Vec<AgentAction>,
    point: Option<(u16, u16, Option<UiElementSummary>)>,
    context: Option<(String, String, String)>,
    can_redirect: bool,
    redirected: bool,
    unresolved: bool,
}
#[derive(Debug, PartialEq)]
pub enum Next {
    Proceed,
    Replan,
    Stop,
}
impl Recovery {
    pub fn observe(
        &mut self,
        ui: &UiTreeSnapshot,
        actions: &[AgentAction],
        effect: Effect,
        reviewed: bool,
    ) {
        if matches!(effect, Effect::Changed(_)) {
            self.unresolved = false;
            return;
        }
        self.unresolved = true;
        self.previous = actions.to_vec();
        self.point = actions
            .iter()
            .find_map(|a| clicked(a, ui))
            .map(|(x, y, e)| (x, y, e.cloned()));
        self.context = ui
            .app_id
            .clone()
            .map(|app| (app, ui.window_title.clone(), ui.platform.clone()));
        self.can_redirect = same_window(ui, ui)
            && effect == Effect::Quiet
            && !reviewed
            && matches!(
                actions,
                [AgentAction::ClickElement {
                    button: None,
                    double: false,
                    ..
                } | AgentAction::Click { button: None, .. }]
            );
    }

    fn duplicate(&self, ui: &UiTreeSnapshot, actions: &[AgentAction]) -> bool {
        if crate::feedback::repeated_input(&self.previous, actions)
            || (self.previous.iter().any(submitted) && actions.iter().any(submitted))
        {
            return true;
        }
        let Some((x, y, old)) = &self.point else {
            return false;
        };
        actions
            .iter()
            .filter_map(|a| clicked(a, ui))
            .any(|(u, v, new)| {
                (x.abs_diff(u) <= 5 && y.abs_diff(v) <= 5)
                    || old.as_ref().is_some_and(|el| {
                        (el.x.abs_diff(u) <= el.w / 2 && el.y.abs_diff(v) <= el.h / 2)
                            || new.is_some_and(|e| e.role == el.role && e.name == el.name)
                    })
            })
    }

    pub fn prompt(&self) -> Option<&'static str> {
        if !self.unresolved {
            return None;
        }
        if self.can_redirect {
            Some("An earlier click was dispatched with no verified response. Inspect the new screen. Do not click that target again by any method. If another visible control can achieve the same goal, propose ONE distinct click_element. Otherwise ask for clarification with no actions. Do not switch apps, type or submit.")
        } else {
            Some("The previous input may have succeeded silently. Do not send more input or claim success. Explain what is uncertain with no actions.")
        }
    }

    pub fn next(&mut self, ui: &UiTreeSnapshot, actions: &[AgentAction]) -> Next {
        if actions.is_empty() {
            return Next::Proceed;
        }
        let repeat = self.duplicate(ui, actions);
        if !self.unresolved {
            return if repeat { Next::Stop } else { Next::Proceed };
        }
        if !self.can_redirect
            || !same_window(ui, ui)
            || !self.context.as_ref().is_some_and(|(app, title, platform)| {
                Some(app) == ui.app_id.as_ref()
                    && title == &ui.window_title
                    && platform == &ui.platform
            })
        {
            return Next::Stop;
        }
        if !repeat
            && matches!(actions,[AgentAction::ClickElement{id,button:None,double:false}]
            if ui.elements.iter().any(|e|e.id==*id && unique_match(ui,e).is_some()))
        {
            self.can_redirect = false;
            return Next::Proceed;
        }
        if self.redirected {
            return Next::Stop;
        }
        self.redirected = true;
        Next::Replan
    }
    pub fn reviewing_alternative(&self) -> bool {
        self.unresolved && self.can_redirect
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ui() -> UiTreeSnapshot {
        let btn = |id, x, name: &str| UiElementSummary {
            id,
            x,
            y: 400,
            w: 100,
            h: 60,
            role: "Button".into(),
            name: name.into(),
            enabled: true,
            focused: false,
        };
        UiTreeSnapshot {
            app_id: Some("editor".into()),
            platform: "windows".into(),
            window_title: "Doc".into(),
            elements: vec![btn(1, 150, "Open"), btn(2, 610, "Browse")],
            capture_ms: 0,
            permission_warning: None,
        }
    }
    fn click(id: usize) -> [AgentAction; 1] {
        [AgentAction::ClickElement {
            id,
            button: None,
            double: false,
        }]
    }
    #[test]
    fn moving_target_must_be_unique_and_stay_in_window() {
        let old = ui();
        let mut fresh = old.clone();
        fresh.elements[0].x = 350;
        fresh.elements[0].id = 9;
        assert_eq!(relocate(&old, &fresh, 1), Some(9));
        fresh.app_id = None;
        assert_eq!(relocate(&old, &fresh, 1), None);
        fresh.app_id = old.app_id.clone();
        fresh.elements[1].name = "Open".into();
        assert_eq!(relocate(&old, &fresh, 1), None);
    }
    #[test]
    fn quiet_click_rejects_coordinate_replay_and_allows_one_reviewed_alternative() {
        let mut r = Recovery::default();
        let u = ui();
        r.observe(&u, &click(1), Effect::Quiet, false);
        assert_eq!(
            r.next(
                &u,
                &[AgentAction::Click {
                    x: 155,
                    y: 405,
                    button: None,
                    label: None
                }]
            ),
            Next::Replan
        );
        assert!(r.reviewing_alternative());
        assert_eq!(r.next(&u, &click(2)), Next::Proceed);
        r.observe(&u, &click(2), Effect::Quiet, true);
        assert_eq!(r.next(&u, &click(1)), Next::Stop);
    }
    #[test]
    fn never_replay_submission_or_unknown_result() {
        let u = ui();
        for (actions, effect) in [
            (click(1), Effect::Unknown),
            (
                [AgentAction::TypeText {
                    text: "hello".into(),
                    submit: true,
                }],
                Effect::Quiet,
            ),
        ] {
            let mut r = Recovery::default();
            r.observe(&u, &actions, effect, false);
            assert_eq!(r.next(&u, &click(2)), Next::Stop);
        }
        let mut r = Recovery::default();
        r.observe(&u, &click(1), Effect::Quiet, false);
        assert_eq!(r.next(&u, &click(1)), Next::Replan);
        assert_eq!(r.next(&u, &click(1)), Next::Stop);
        let mut changed = u.clone();
        changed.window_title = "Different".into();
        assert_eq!(r.next(&changed, &click(2)), Next::Stop);
    }
    #[test]
    fn page_keys_only_on_focused_documents() {
        let mut u = ui();
        let wheel = [AgentAction::Scroll {
            x: None,
            y: None,
            dx: 0,
            dy: 3,
        }];
        assert_eq!(Page::for_wheel(&wheel, &u), None);
        let el = &mut u.elements[0];
        el.focused = true;
        el.w = 650;
        el.h = 750;
        el.role = "Document".into();
        assert_eq!(Page::for_wheel(&wheel, &u), Some(Page::Down));
        assert!(same_document(&u, &u));
        let mut other = u.clone();
        other.elements[0].role = "Edit".into();
        assert!(!same_document(&u, &other));
        assert_eq!(Page::for_wheel(&wheel, &other), None);
    }
}
