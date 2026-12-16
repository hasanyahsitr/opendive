//! One launch per target and task, including requests arriving through voice shortcuts.
//! Persist only timings for built-in application and interaction categories.
use crate::{
    platform_win::{self, WindowInfo},
    schema::AgentAction,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    key: String,
    value: String,
    web: bool,
    shared: Option<crate::ws_bridge::DomSnapshot>,
    labels: &'static [&'static str],
}

impl Target {
    pub fn from_action(action: &AgentAction) -> Result<Option<Self>, String> {
        match action {
            AgentAction::LaunchApp { app } => {
                let value = platform_win::validate_safe_app_name(app)?;
                let name = value.trim().to_lowercase();
                if matches!(name.as_str(), "youtube" | "youtube.com" | "www.youtube.com") {
                    return Self::from_action(&AgentAction::OpenUrl {
                        url: "https://www.youtube.com/".into(),
                    });
                }
                let (alias, labels): (&str, &[&str]) = match name.trim_end_matches(".exe") {
                    "paint" | "painti" | "mspaint" | "boya" => ("paint", &["paint", "mspaint"]),
                    "chrome" | "google chrome" | "krom" | "chrom" => {
                        ("chrome", &["google chrome", "chrome"])
                    }
                    "msedge" | "microsoft edge" | "edge" => ("edge", &["microsoft edge"]),
                    "notepad" | "not defteri" => ("notepad", &["notepad", "not defteri"]),
                    "calc" | "calculator" | "hesap makinesi" => {
                        ("calc", &["calculator", "hesap makinesi"])
                    }
                    "vscode" | "code" | "visual studio code" | "vs code" => {
                        ("vscode", &["visual studio code"])
                    }
                    "firefox" | "mozilla firefox" => ("firefox", &["mozilla firefox", "firefox"]),
                    "winword" | "word" | "microsoft word" => ("word", &["word", "microsoft word"]),
                    "excel" | "microsoft excel" => ("excel", &["excel", "microsoft excel"]),
                    "powerpoint" | "powerpnt" | "microsoft powerpoint" => {
                        ("powerpoint", &["powerpoint", "microsoft powerpoint"])
                    }
                    "explorer" | "file explorer" | "dosya gezgini" | "finder" => {
                        ("explorer", &["file explorer", "dosya gezgini", "finder"])
                    }
                    "teams" | "microsoft teams" => ("teams", &["microsoft teams"]),
                    "settings" | "ayarlar" => ("settings", &["settings", "ayarlar"]),
                    "control panel" | "control" | "denetim masası" => {
                        ("control", &["control panel", "denetim masası"])
                    }
                    "spotify" => ("spotify", &["spotify"]),
                    "capcut" | "cap cut" => ("capcut", &["capcut", "cap cut"]),
                    "canva" => ("canva", &["canva"]),
                    other => (other, &[]),
                };
                Ok(Some(Self {
                    key: format!("app:{alias}"),
                    web: false,
                    shared: None,
                    value,
                    labels,
                }))
            }
            AgentAction::OpenUrl { url } => {
                let value = platform_win::validate_safe_open_url(url)?;
                let u = url::Url::parse(&value).map_err(|e| e.to_string())?;
                let raw_host = u.host_str().unwrap_or_default();
                let host = raw_host.strip_prefix("www.").unwrap_or(raw_host);
                let home = u.path() == "/"
                    && u.query().is_none()
                    && u.fragment().is_none()
                    && u.port().is_none();
                let (key, labels): (String, &[&str]) = match (host, home) {
                    ("youtube.com" | "m.youtube.com", true) => {
                        ("site:youtube".into(), &["youtube"])
                    }
                    ("mail.google.com", true) => ("site:gmail".into(), &["gmail"]),
                    ("github.com", true) => ("site:github".into(), &["github"]),
                    ("youtube.com" | "m.youtube.com", false)
                        if u.port().is_none() && u.path().starts_with("/shorts/") =>
                    {
                        let id = u.path().trim_end_matches('/');
                        (format!("short:{id}"), &[])
                    }
                    _ => (value.clone(), &[]),
                };
                Ok(Some(Self {
                    key,
                    web: true,
                    shared: None,
                    value,
                    labels,
                }))
            }
            _ => Ok(None),
        }
    }
    pub fn bind(&mut self, snapshot: Option<crate::ws_bridge::DomSnapshot>) {
        if !self.key.starts_with("short:") {
            return;
        }
        self.shared = snapshot.filter(|snap| {
            Self::from_action(&AgentAction::OpenUrl {
                url: snap.url.clone(),
            })
            .ok()
            .flatten()
            .is_some_and(|other| other.key == self.key)
        });
    }
    fn matches(&self, title: &str) -> bool {
        if let Some(page) = &self.shared {
            return page.matches(title);
        }

        let title = title.trim().to_lowercase();
        if self.key == "app:paint" {
            let clean = title.trim_matches(|c: char| {
                c.is_whitespace() || matches!(c, '*' | '\u{200e}' | '\u{200f}')
            });
            let name = clean.rsplit(['-', '–', '—']).next().unwrap_or("").trim();
            return matches!(name, "paint" | "mspaint" | "microsoft paint");
        }
        let mut parts = title.rsplit(" - ");
        let app = parts.next().unwrap_or_default();
        if self.web {
            if ![
                "google chrome",
                "microsoft edge",
                "mozilla firefox",
                "brave",
                "chrome",
            ]
            .iter()
            .any(|browser| {
                app == *browser
                    || title.ends_with(&format!("— {browser}"))
                    || title.ends_with(&format!("– {browser}"))
                    || title.ends_with(&format!("and {browser}"))
            }) {
                return false;
            }
            let mut site = title.split(" — ").next().unwrap_or("").split(" - ");
            return site.any(|v| {
                let v = v
                    .split_once(") ")
                    .filter(|(n, _)| {
                        n.strip_prefix('(')
                            .is_some_and(|p| p.bytes().all(|c| c.is_ascii_digit()))
                    })
                    .map_or(v, |(_, title)| title);
                self.labels.contains(&v)
            });
        }
        self.labels.contains(&app) || (self.labels.is_empty() && title == self.value.to_lowercase())
    }
}
#[derive(Default, Serialize, Deserialize, Debug)]
struct Sample {
    successes: u32,
    latency_ms: u64,
    misses: u8,
    #[serde(default)]
    slow_responses: u8,
}
impl Sample {
    fn observe(&mut self, ms: Option<u64>) {
        if let Some(ms) = ms {
            let ms = ms.clamp(1, 5000);
            self.latency_ms = if self.successes == 0 {
                ms
            } else {
                (self.latency_ms.min(5000) * 3 + ms) / 4
            };
            self.successes = self.successes.saturating_add(1);
            self.misses = 0;
        } else {
            self.misses = self.misses.saturating_add(1);
            if self.misses >= 2 {
                *self = Self::default();
            }
        }
    }
    fn response_budget(&self) -> u64 {
        if self.slow_responses > 0 {
            // Retain a little more observation time for an unresponsive app.
            // The initial probe still runs at 30 ms and returns immediately on change.
            240 + u64::from(self.slow_responses.min(3)) * 180
        } else if self.successes >= 3 && self.misses == 0 {
            self.latency_ms.saturating_mul(3).clamp(105, 420)
        } else {
            240
        }
    }
    fn budget(&self) -> u64 {
        if self.successes >= 3 && self.misses == 0 {
            self.latency_ms.saturating_mul(2).clamp(600, 5000)
        } else {
            2500
        }
    }
}

pub struct Launches {
    path: PathBuf,
    samples: HashMap<String, Sample>,
    recent: HashMap<String, Instant>,
    task: u64,
    seen: HashSet<String>,
}
impl Launches {
    pub fn new(path: PathBuf) -> Self {
        let samples = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path,
            samples,
            recent: HashMap::new(),
            task: 0,
            seen: HashSet::new(),
        }
    }
    pub fn reset(&mut self) -> Result<(), String> {
        if let Err(e) = std::fs::remove_file(&self.path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(e.to_string());
            }
        }
        self.samples.clear();
        self.recent.clear();
        Ok(())
    }
    pub fn summary(&self) -> Vec<String> {
        let mut v = self
            .samples
            .iter()
            .map(|(k, s)| {
                format!(
                    "{k} · {} ✓ · {} ms · {} ms",
                    s.successes,
                    s.latency_ms,
                    if k.starts_with("ui:") {
                        s.response_budget()
                    } else {
                        s.budget()
                    }
                )
            })
            .collect::<Vec<_>>();
        v.sort();
        v
    }
    fn begin(&mut self, run: u64) {
        if self.task != run {
            self.task = run;
            self.seen.clear();
        }
    }
    fn reserve(&mut self, run: u64, target: &Target) -> bool {
        self.begin(run);
        self.recent
            .retain(|_, t| t.elapsed() < Duration::from_secs(15));
        if !self.seen.insert(target.key.clone()) || self.recent.contains_key(&target.key) {
            return false;
        }
        self.recent.insert(target.key.clone(), Instant::now());
        true
    }
    fn observe(&mut self, target: &Target, ms: Option<u64>) {
        if target.labels.is_empty() {
            return;
        }
        self.save_sample(target.key.clone(), ms);
    }
    fn response_key(action: crate::feedback::Interaction, scope: Option<&str>) -> String {
        match scope {
            Some(scope) => format!("{}@{}", action.key(), scope),
            None => action.key().into(),
        }
    }
    pub fn prefers_page(&self, page: crate::recovery::Page, scope: &str) -> bool {
        self.samples
            .get(&Self::response_key(page.kind(), Some(scope)))
            .is_some_and(|s| s.successes >= 2 && s.misses == 0)
    }
    pub fn response_budget(
        &self,
        action: crate::feedback::Interaction,
        scope: Option<&str>,
    ) -> u64 {
        self.samples
            .get(&Self::response_key(action, scope))
            .map(Sample::response_budget)
            .unwrap_or(240)
    }
    pub fn observe_response(
        &mut self,
        action: crate::feedback::Interaction,
        effect: crate::feedback::Effect,
        scope: Option<&str>,
    ) {
        use crate::feedback::Effect;
        let key = Self::response_key(action, scope);
        if effect == Effect::Unknown && !self.samples.contains_key(&key) {
            return;
        }
        if !self.samples.contains_key(&key)
            && self.samples.keys().filter(|k| k.starts_with("ui:")).count() >= 256
        {
            if let Some(least) = self
                .samples
                .iter()
                .filter(|(k, _)| k.starts_with("ui:"))
                .min_by_key(|(_, v)| v.successes)
                .map(|(k, _)| k.clone())
            {
                self.samples.remove(&least);
            }
        }
        let sample = self.samples.entry(key).or_default();
        let previous = sample.slow_responses;
        match effect {
            Effect::Changed(ms) => {
                sample.observe(Some(ms));
                if ms <= 240 {
                    sample.slow_responses = previous.saturating_sub(1)
                }
            }
            Effect::Quiet | Effect::Unknown => {
                sample.observe(None);
                // Screen capture failures are not evidence of a slow app.
                sample.slow_responses = if effect == Effect::Quiet && scope.is_some() {
                    previous.saturating_add(1).min(3)
                } else {
                    previous
                };
            }
        }
        self.persist_samples();
    }
    fn save_sample(&mut self, key: String, ms: Option<u64>) {
        self.samples.entry(key).or_default().observe(ms);
        self.persist_samples();
    }
    fn persist_samples(&self) {
        if let Ok(bytes) = serde_json::to_vec(&self.samples) {
            if let Err(err) = crate::settings::write_private(&self.path, &bytes) {
                tracing::warn!("Learning save failed: {err}");
            }
        }
    }
    pub async fn ensure(
        &mut self,
        run: u64,
        t: Target,
        cancel: &CancellationToken,
        learn: bool,
    ) -> Result<Outcome, String> {
        let desktop = Native {
            monitors: tokio::task::spawn_blocking(crate::capture::list_monitors)
                .await
                .map_err(|e| e.to_string())?
                .unwrap_or_default()
                .into(),
        };
        self.ensure_with(run, t, cancel, learn, &desktop).await
    }

    async fn ensure_with(
        &mut self,
        run: u64,
        t: Target,
        cancel: &CancellationToken,
        learn: bool,
        desktop: &impl Desktop,
    ) -> Result<Outcome, String> {
        if cancel.is_cancelled() {
            return Err("Cancelled".into());
        }
        let visible = desktop.windows().await?;
        if cancel.is_cancelled() {
            return Err("Cancelled".into());
        }
        self.begin(run);
        if let Some(found) = select(desktop, &t, &visible) {
            self.seen.insert(t.key.clone());
            return ready(desktop, &t, found, cancel).await;
        }
        if !self.reserve(run, &t) {
            return Ok(Outcome::Duplicate);
        }
        let start = Instant::now();
        if let Err(e) = desktop.launch(&t, cancel).await {
            self.recent.remove(&t.key);
            return Err(e);
        }
        let mut limit = if learn {
            self.samples.get(&t.key).map(Sample::budget).unwrap_or(2500)
        } else {
            2500
        };
        // Windows Store Paint sometimes creates the visible window several seconds after launch.
        // Polling returns as soon as it appears, including on a warm launch.
        if t.key == "app:paint" {
            limit = limit.max(5000);
        }
        if desktop.can_observe() && !t.labels.is_empty() {
            while start.elapsed() < Duration::from_millis(limit) {
                tokio::select! {_=cancel.cancelled()=>return Err("Cancelled".into()),_=tokio::time::sleep(Duration::from_millis(60))=>{}}
                let visible = desktop.windows().await?;
                if let Some(win) = select(desktop, &t, &visible).filter(|w| !w.minimized) {
                    let result = ready(desktop, &t, win, cancel).await?;
                    if learn {
                        self.observe(&t, Some(start.elapsed().as_millis() as u64));
                    }
                    return Ok(result);
                }
            }
            if learn {
                self.observe(&t, None);
            }
        }
        Ok(Outcome::Requested)
    }
}
fn select<'a>(
    desktop: &impl Desktop,
    t: &Target,
    windows: &'a [WindowInfo],
) -> Option<&'a WindowInfo> {
    windows
        .iter()
        .filter(|w| desktop.matches_window(t, w))
        .min_by_key(|w| (!w.is_foreground, w.minimized))
}

async fn ready(
    desktop: &impl Desktop,
    t: &Target,
    win: &WindowInfo,
    cancel: &CancellationToken,
) -> Result<Outcome, String> {
    if cancel.is_cancelled() {
        return Err("Cancelled".into());
    }
    if win.is_foreground && !win.minimized {
        return Ok(Outcome::Ready(win.monitor_index));
    }
    let focused = desktop.focus(win, cancel).await?;
    if !focused.is_foreground
        || !desktop.matches_window(t, &focused)
        || (win.process_id != 0
            && (win.hwnd != focused.hwnd || win.process_id != focused.process_id))
    {
        return Err("Target changed".into());
    }
    Ok(Outcome::Ready(focused.monitor_index))
}

trait Desktop {
    fn matches_window(&self, t: &Target, w: &WindowInfo) -> bool {
        t.matches(&w.title)
    }
    fn can_observe(&self) -> bool;
    async fn windows(&self) -> Result<Vec<WindowInfo>, String>;
    async fn focus(
        &self,
        win: &WindowInfo,
        cancel: &CancellationToken,
    ) -> Result<WindowInfo, String>;
    async fn launch(&self, t: &Target, cancel: &CancellationToken) -> Result<(), String>;
}
struct Native {
    monitors: std::sync::Arc<[crate::capture::MonitorInfo]>,
}
impl Desktop for Native {
    fn matches_window(&self, t: &Target, w: &WindowInfo) -> bool {
        if cfg!(target_os = "windows") && t.key == "app:paint" {
            // Store Paint may have a localized title. Ignore unrelated browser tabs.
            return platform_win::is_paint_window(w);
        }
        #[cfg(target_os = "windows")]
        if matches!(t.key.as_str(), "app:capcut" | "app:canva") {
            return platform_win::process_image(w.process_id).is_some_and(|path| {
                let exe = path.rsplit('\\').next().unwrap_or_default();
                matches!(
                    (t.key.as_str(), exe),
                    ("app:capcut", "capcut.exe") | ("app:canva", "canva.exe")
                )
            });
        }
        t.matches(&w.title)
    }
    fn can_observe(&self) -> bool {
        cfg!(any(target_os = "windows", target_os = "macos"))
    }
    async fn windows(&self) -> Result<Vec<WindowInfo>, String> {
        let monitors = self.monitors.clone();
        tokio::task::spawn_blocking(move || platform_win::list_visible_windows(&monitors))
            .await
            .map_err(|e| e.to_string())
    }
    async fn focus(
        &self,
        win: &WindowInfo,
        cancel: &CancellationToken,
    ) -> Result<WindowInfo, String> {
        let title = win.title.clone();
        let token = cancel.clone();
        let monitors = self.monitors.clone();
        tokio::task::spawn_blocking(move || {
            if token.is_cancelled() {
                return Err("Cancelled".into());
            }
            platform_win::focus_window_by_title(&title, &monitors)
        })
        .await
        .map_err(|e| e.to_string())?
    }
    async fn launch(&self, t: &Target, cancel: &CancellationToken) -> Result<(), String> {
        let token = cancel.clone();
        let value = t.value.clone();
        let web = t.web;
        tokio::task::spawn_blocking(move || {
            if token.is_cancelled() {
                return Err("Cancelled".into());
            }
            if web {
                platform_win::open_url_native(&value)
            } else {
                platform_win::launch_app_cancellable(&value, &token)
            }
            .map(|_| ())
        })
        .await
        .map_err(|e| e.to_string())?
    }
}
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Ready(Option<usize>),
    Requested,
    Duplicate,
}

#[cfg(test)]
mod tests {
    use super::*;
    fn app(name: &str) -> Target {
        Target::from_action(&AgentAction::LaunchApp { app: name.into() })
            .unwrap()
            .unwrap()
    }
    fn site(url: &str) -> Target {
        Target::from_action(&AgentAction::OpenUrl { url: url.into() })
            .unwrap()
            .unwrap()
    }
    #[test]
    fn page_preferences_are_scoped_directional_and_reversible() {
        use crate::{feedback::Effect, recovery::Page};
        let d = tempfile::tempdir().unwrap();
        let mut l = Launches::new(d.path().join("test.json"));
        for _ in 0..2 {
            assert!(!l.prefers_page(Page::Down, "viewer"));
            l.observe_response(Page::Down.kind(), Effect::Changed(120), Some("viewer"));
        }
        assert!(l.prefers_page(Page::Down, "viewer"));
        assert!(!l.prefers_page(Page::Down, "editor"));
        assert!(!l.prefers_page(Page::Up, "viewer"));
        l.observe_response(Page::Down.kind(), Effect::Unknown, Some("viewer"));
        assert!(!l.prefers_page(Page::Down, "viewer"));
    }
    #[test]
    fn response_timings_are_bounded_persistent_and_resettable() {
        use crate::feedback::{Effect, Interaction::*};
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("times.json");
        let mut l = Launches::new(file.clone());
        for _ in 0..3 {
            l.observe_response(Click, Effect::Changed(31), Some("a"));
        }
        let mut l = Launches::new(file.clone());
        assert_eq!(l.response_budget(Click, Some("a")), 105);
        assert_eq!(l.response_budget(Type, None), 240);
        assert_eq!(l.response_budget(Click, Some("b")), 240);
        l.observe_response(Click, Effect::Quiet, Some("a"));
        assert_eq!(l.response_budget(Click, Some("a")), 420);
        for _ in 0..5 {
            l.observe_response(Click, Effect::Quiet, Some("a"));
        }
        let mut l = Launches::new(file.clone());
        assert_eq!(l.response_budget(Click, Some("a")), 780);
        assert_eq!(l.response_budget(Click, Some("b")), 240);
        assert_eq!(l.response_budget(Type, Some("a")), 240);
        l.observe_response(Click, Effect::Unknown, Some("a"));
        assert_eq!(l.response_budget(Click, Some("a")), 780);
        for _ in 0..3 {
            l.observe_response(Click, Effect::Changed(50), Some("a"));
        }
        assert_eq!(l.response_budget(Click, Some("a")), 150);
        l.reset().unwrap();
        assert!(!file.exists());
        assert!(l.summary().is_empty());
    }

    #[test]
    fn seven_youtube_and_three_paint_requests_only_reserve_once_each() {
        let mut l = Launches::new(PathBuf::new());
        let mut dispatched = 0;
        for url in [
            "https://www.youtube.com",
            "https://youtube.com/",
            "https://m.youtube.com",
            "https://youtube.com",
            "https://www.youtube.com/",
            "https://youtube.com",
            "https://youtube.com",
        ] {
            dispatched += usize::from(l.reserve(1, &site(url)));
        }
        assert_eq!(dispatched, 1);
        assert!(!l.reserve(1, &app("YouTube")));
        for name in ["Paint", "mspaint.exe", "boya"] {
            dispatched += usize::from(l.reserve(1, &app(name)));
        }
        assert_eq!(dispatched, 2);
        l.recent.clear();
        assert!(!l.reserve(1, &app("paint")));
        assert!(l.reserve(2, &app("paint")));
        assert!(!l.reserve(3, &app("mspaint")));
        assert!(l.reserve(3, &site("https://youtube.com/shorts/AbC")));
        assert!(l.reserve(3, &site("https://youtube.com/shorts/abc")));
    }
    #[derive(Default)]
    struct Simulated {
        opened: std::cell::Cell<usize>,
        polls: std::cell::Cell<usize>,
        delay: usize,
        title: &'static str,
    }
    impl Desktop for Simulated {
        fn can_observe(&self) -> bool {
            true
        }
        async fn windows(&self) -> Result<Vec<WindowInfo>, String> {
            self.polls.set(self.polls.get() + 1);
            let found = self.polls.get() > self.delay;
            Ok(vec![WindowInfo {
                hwnd: 1,
                process_id: 2,
                title: if found {
                    self.title
                } else {
                    "Unrelated window"
                }
                .to_owned(),
                left: 0,
                top: 0,
                width: 800,
                height: 600,
                monitor_index: Some(1),
                is_foreground: !found,
                minimized: false,
            }])
        }
        async fn focus(&self, w: &WindowInfo, _: &CancellationToken) -> Result<WindowInfo, String> {
            assert_eq!(w.title, self.title);
            Ok(WindowInfo {
                is_foreground: true,
                ..w.clone()
            })
        }
        async fn launch(&self, _: &Target, _: &CancellationToken) -> Result<(), String> {
            self.opened.set(self.opened.get() + 1);
            Ok(())
        }
    }
    #[tokio::test]
    async fn existing_or_slow_window_is_reused_across_tool_invocations() {
        for delay in [0, 2] {
            for (target, title, n) in [
                (app("mspaint"), "Adsız - Paint", 3),
                (
                    site("https://www.youtube.com"),
                    "(2) YouTube - Google Chrome",
                    7,
                ),
            ] {
                let mut launches = Launches::new(PathBuf::new());
                let desktop = Simulated {
                    title,
                    delay,
                    ..Default::default()
                };
                let token = CancellationToken::new();
                for _ in 0..n {
                    assert_eq!(
                        launches
                            .ensure_with(7, target.clone(), &token, false, &desktop)
                            .await
                            .unwrap(),
                        Outcome::Ready(Some(1))
                    );
                }
                assert_eq!(desktop.opened.get(), usize::from(delay != 0));
                assert!(launches.samples.is_empty());
                launches.recent.clear();
                assert!(!launches.reserve(7, &target));
                token.cancel();
                assert!(launches
                    .ensure_with(8, target, &token, false, &desktop)
                    .await
                    .is_err());
            }
        }
    }
    #[test]
    fn titles_are_target_specific() {
        let mut short = site("https://youtube.com/shorts/AbC12345678");
        let snap = crate::ws_bridge::DomSnapshot {
            title: "Same title - YouTube".into(),
            url: "https://www.youtube.com/shorts/AbC12345678".into(),
            elements: vec![],
        };
        let title = "Same title - YouTube - Google Chrome";
        let mut other = site("https://youtube.com/shorts/DifferentID");
        other.bind(Some(snap.clone()));
        assert!(!other.matches(title));
        short.bind(Some(snap));
        assert!(short.matches(title));
        assert!(!short.matches("Another title - YouTube - Google Chrome"));
        assert_eq!(
            site("https://www.youtube.com/shorts/AbC?si=123").key,
            site("https://youtube.com/shorts/AbC").key
        );
        assert!(app("paint").matches("Adsız - Paint"));
        assert!(app("paint").matches("*Adsız — Paint"));
        assert!(app("paint").matches("Untitled – Microsoft Paint"));
        assert!(!app("paint").matches("Paint.NET"));
        assert!(!app("paint").matches("Paint tutorial - YouTube - Google Chrome"));
        assert!(site("https://youtube.com").matches("Short - YouTube - Google Chrome"));
        assert!(!site("https://youtube.com/shorts/ab").matches("Short - YouTube - Google Chrome"));
    }
    #[test]
    fn learning_survives_restart_and_forgets_after_misses() {
        let dir = std::env::temp_dir().join(format!("od-learn-{}", std::process::id()));
        let path = dir.join("learning.json");
        let mut l = Launches::new(path.clone());
        for _ in 0..3 {
            l.observe(&app("paint"), Some(210));
        }
        l.observe(&site("https://example.org/private"), Some(10));
        let mut l = Launches::new(path.clone());
        assert_eq!(l.samples.len(), 1);
        assert_eq!(l.samples["app:paint"].budget(), 600);
        for _ in 0..2 {
            l.observe(&app("paint"), None);
        }
        assert_eq!(l.samples["app:paint"].budget(), 2500);
        l.reset().unwrap();
        assert!(!path.exists());
    }
}
