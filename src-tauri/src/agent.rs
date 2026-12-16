use crate::feedback::{Effect, Interaction, Probe};
use crate::launch::{Launches, Outcome, Target};
use crate::recovery::{self, Next, Page, Recovery};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tokio::sync::{oneshot, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use crate::capture::{capture_monitor_raw, format_monitors_for_llm, FrameDeduplicator};
use crate::coords::MonitorBounds;
use crate::input::{execute_batch, BatchEvent, BatchOutcome, EnigoInputDriver};
use crate::platform_win::{self, format_windows_for_llm};
use crate::providers::{
    build_system_prompt, choose_thinking_budget, ConversationTurn, LlmClient, ProviderError,
};
use crate::safety::{approval_summary, evaluate_turn};
use crate::schema::{parse_agent_response, AgentAction, Annotation};
use crate::settings::{save_settings, AgentMode, AppSettings, SecretStore};
use crate::system_tools;
use crate::ui_tree::{focused_window_center, read_active_ui_tree, UiElementSummary};
use crate::ws_bridge::WsBridge;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Idle,
    Capturing,
    Thinking,
    AwaitingConfirmation,
    Executing,
    Error,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusEvent {
    pub status: AgentStatus,
    pub step: usize,
    pub detail: String,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentErrorEvent {
    pub message: String,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentReplyEvent {
    pub text: String,
    pub speak: bool,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TelemetryEvent {
    pub capture_ms: u64,
    pub ui_tree_ms: u64,
    pub llm_ms: u64,
    pub exec_ms: u64,
    pub payload_kb: usize,
    pub ui_elements: usize,
    pub frame_changed: bool,
    pub window_title: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OverlayRenderEvent {
    pub annotations: Vec<Annotation>,
    pub overlay_text: String,
    pub mode: AgentMode,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfirmationRequestEvent {
    pub id: u64,
    pub run_id: u64,
    pub window_title: String,
    pub reasons: Vec<String>,
    pub target_control: Option<String>,
    pub matched_keywords: Vec<String>,
    pub actions: Vec<AgentAction>,
    pub overlay_text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CursorMoveEvent {
    pub x: u16,
    pub y: u16,
}

#[derive(Debug, Clone, Serialize)]
pub struct CursorClickEvent {
    pub x: u16,
    pub y: u16,
    pub button: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentSnapshot {
    pub status: AgentStatus,
    pub active: bool,
    pub step: usize,
    pub detail: String,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn resolve_click_element(
    id: usize,
    button: Option<String>,
    double: bool,
    elements: &[UiElementSummary],
) -> Result<AgentAction, String> {
    let Some(el) = elements.iter().find(|e| e.id == id) else {
        return Err(format!(
            "click_element failed: UI element #{id} not present in active screen list"
        ));
    };
    if !el.enabled {
        return Err("Target element disabled".into());
    }
    let label = Some(el.name.clone());
    if double {
        Ok(AgentAction::DoubleClick {
            x: el.x,
            y: el.y,
            label,
        })
    } else if button
        .as_deref()
        .map(|b| b.eq_ignore_ascii_case("right"))
        .unwrap_or(false)
    {
        Ok(AgentAction::RightClick {
            x: el.x,
            y: el.y,
            label,
        })
    } else {
        Ok(AgentAction::Click {
            x: el.x,
            y: el.y,
            button,
            label,
        })
    }
}

fn declines_launch(prompt: &str) -> bool {
    let normalized = prompt.to_lowercase().replace('’', "'");
    normalized
        .split(|c: char| !c.is_alphabetic())
        .any(|word| matches!(word, "açma" | "açmayın" | "açmasın" | "başlatma"))
        || ["don't", "do not", "never"].iter().any(|prefix| {
            ["open", "launch", "start"]
                .iter()
                .any(|verb| normalized.contains(&format!("{prefix} {verb}")))
        })
}

fn simple_target(prompt: &str) -> Option<&str> {
    let trimmed = prompt.trim().trim_end_matches(['!', ',']);
    let mut words = trimmed.split_whitespace();
    let first = words.next()?;
    if words.next().is_none() && (first.starts_with("https://") || first.starts_with("http://")) {
        return Some(first);
    }
    let verbs = [
        "open", "launch", "start", "visit", "show", "aç", "ac", "başlat", "baslat", "git", "gir",
    ];
    let last = trimmed.split_whitespace().next_back()?;
    let target = if verbs.contains(&first.to_lowercase().as_str()) {
        trimmed[first.len()..].trim()
    } else if verbs.contains(&last.trim_end_matches('.').to_lowercase().as_str()) {
        trimmed[..trimmed.len() - last.len()].trim()
    } else if trimmed.to_ascii_lowercase().starts_with("go to ") {
        trimmed[6..].trim()
    } else {
        return None;
    };
    (!target.is_empty()).then_some(target)
}

// Only an explicit leading launch clause can skip the first model request.
// Continue with the original goal once the window has been observed.
fn opening_clause(prompt: &str) -> Option<(AgentAction, String)> {
    if declines_launch(prompt) || prompt.contains('?') {
        return None;
    }
    let normalized = prompt.trim().replace('İ', "i").to_lowercase();
    let (first, rest) = normalized
        .split_once([',', ';'])
        .or_else(|| normalized.split_once(" ve "))
        .or_else(|| normalized.split_once(" and "))?;
    if rest.trim().is_empty() {
        return None;
    }
    match first.trim() {
        "paint aç" | "paint'i aç" | "open paint" | "youtube aç" | "youtube'u aç"
        | "open youtube" => direct_action(first.trim()),
        _ => None,
    }
}

fn is_paint_name(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "paint" | "mspaint" | "mspaint.exe"
    )
}

// Prepare only actions that can actually be executed against this observation.
// A native tool invalidates later coordinates. Never ask about a discarded tail.
fn prepare_turn(plan: &mut crate::schema::AgentTurnResponse, goal: &str, paint_active: bool) {
    use AgentAction::*;
    let normalized = goal.replace('İ', "i").to_lowercase().replace('’', "'");
    let paint_task = [
        "paint aç",
        "paint'i aç",
        "painti aç",
        "open paint",
        "paint'te ",
        "paintte ",
    ]
    .iter()
    .any(|p| normalized.trim_start().starts_with(p));
    if paint_task
        && !declines_launch(goal)
        && !goal.contains('?')
        && matches!(plan.actions.as_slice(),
        [Click {..}, TypeText{text,submit:true}] | [TypeText{text,submit:true}] if is_paint_name(text))
    {
        // The model tried to type Paint into Start. Do not send Enter to an
        // arbitrary focused field. The normal launch path reuses existing windows.
        plan.actions = vec![LaunchApp {
            app: "paint".into(),
        }];
        plan.done = false;
    }
    if paint_active && plan.actions.iter().any(|a| matches!(a, DrawClock { .. })) {
        plan.actions.retain(|a| {
            !matches!(a,LaunchApp{app} if is_paint_name(app))
                && !matches!(a,FocusWindow{title} if is_paint_name(title))
        });
    }
    if let Some(i) = plan.actions.iter().position(|a| {
        matches!(
            a,
            OpenUrl { .. }
                | LaunchApp { .. }
                | FocusWindow { .. }
                | SwitchMonitor { .. }
                | ManageWindow { .. }
                | SystemQuery { .. }
                | SystemControl { .. }
                | RunShell { .. }
                | ClipboardRead
                | ClipboardWrite { .. }
        )
    }) {
        if i + 1 < plan.actions.len() {
            plan.actions.truncate(i + 1);
            plan.done = false;
        }
    }
    if let Some(i) = plan
        .actions
        .iter()
        .position(|a| matches!(a, DrawClock { .. }))
    {
        // A toolbar click or other preparation must happen in its own frame.
        if plan.actions[..i]
            .iter()
            .any(|a| a.is_os_input() && !matches!(a, Wait { .. } | Move { .. }))
        {
            plan.actions.truncate(i);
        } else {
            plan.actions.truncate(i + 1);
            plan.actions
                .retain(|a| !matches!(a, Wait { .. } | Move { .. }));
        }
        plan.done = false;
    }
}

fn installed_count_request(goal: &str) -> bool {
    let text = goal
        .trim()
        .trim_end_matches(['?', '.', '!'])
        .replace('İ', "i")
        .to_lowercase();
    matches!(
        text.as_str(),
        "kaç program yüklü"
            | "bilgisayarımda kaç program yüklü"
            | "bilgisayarda kaç program yüklü"
            | "bilgisayarımda kaç tane program var"
            | "bilgisayarımda kaç tane program yüklü"
            | "bilgisayarımda kaç program var"
            | "bilgisayarımda kaç tane uygulama yüklü"
            | "kaç tane program yüklü"
            | "kaç uygulama yüklü"
            | "bilgisayarımda kaç uygulama var"
            | "kaç program kurulu"
            | "yüklü program sayısı"
            | "how many programs are installed"
            | "how many apps are installed"
            | "count installed programs"
    )
}

fn direct_action(prompt: &str) -> Option<(AgentAction, String)> {
    if declines_launch(prompt) {
        return None;
    }
    if let Some((app, label)) = detect_direct_launch_app(prompt) {
        return Some((AgentAction::LaunchApp { app }, label));
    }
    detect_direct_open_url(prompt).map(|(url, label)| (AgentAction::OpenUrl { url }, label))
}

/// Detects simple, single-step "open website" commands (e.g. "youtube aç",
/// "chrome aç youtube'a gir", "github.com aç") so they execute via native
/// `open_url` without waiting on UIA or LLM vision roundtrips.
pub fn detect_direct_open_url(prompt: &str) -> Option<(String, String)> {
    let normalized = prompt.trim().to_lowercase();
    let target = match normalized.as_str() {
        "chrome aç youtube'a gir" | "chrome aç youtube’a gir" => "youtube",
        _ => simple_target(prompt)?,
    };
    if target.split_whitespace().count() != 1 {
        return None;
    }
    if target.starts_with("https://") || target.starts_with("http://") {
        let valid = platform_win::validate_safe_open_url(target).ok()?;
        let label = url::Url::parse(&valid).ok()?.host_str()?.to_owned();
        return Some((valid, label));
    }
    let lower = target
        .trim_end_matches('.')
        .to_lowercase()
        .replace('’', "'");
    let cleaned = ["'ya", "'ye", "'a", "'e"]
        .iter()
        .find_map(|s| lower.strip_suffix(s))
        .unwrap_or(&lower);
    if cleaned.contains('.')
        && cleaned
            .split('.')
            .all(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        && cleaned.rsplit('.').next()?.len() >= 2
    {
        let valid = platform_win::validate_safe_open_url(&format!("https://{cleaned}")).ok()?;
        return Some((valid, cleaned.to_owned()));
    }

    const SITE_MAP: &[(&[&str], &str, &str)] = &[
        (
            &["youtube", "youtu.be"],
            "https://www.youtube.com",
            "YouTube",
        ),
        (&["gmail"], "https://mail.google.com", "Gmail"),
        (&["google"], "https://www.google.com", "Google"),
        (&["github"], "https://github.com", "GitHub"),
        (&["chatgpt"], "https://chatgpt.com", "ChatGPT"),
        (&["twitter", "x.com"], "https://x.com", "X"),
        (&["reddit"], "https://www.reddit.com", "Reddit"),
        (
            &["wikipedia", "vikipedi"],
            "https://tr.wikipedia.org",
            "Wikipedia",
        ),
        (&["linkedin"], "https://www.linkedin.com", "LinkedIn"),
        (&["netflix"], "https://www.netflix.com", "Netflix"),
        (&["spotify"], "https://open.spotify.com", "Spotify"),
        (&["instagram"], "https://www.instagram.com", "Instagram"),
        (&["twitch"], "https://www.twitch.tv", "Twitch"),
    ];

    for (aliases, url, label) in SITE_MAP {
        if aliases.contains(&cleaned) {
            return Some(((*url).to_string(), (*label).to_string()));
        }
    }

    None
}

/// Detects simple single-step "open desktop app" voice/text requests (e.g. "paint aç",
/// "Painti aç", "not defteri aç") so they launch without UIA or LLM latency.
pub fn detect_direct_launch_app(prompt: &str) -> Option<(String, String)> {
    let norm = simple_target(prompt)?.replace('İ', "i").to_lowercase();
    let norm = norm.replace('’', "'");
    let cleaned = norm.trim_end_matches('.');
    let stems_match = |stem: &str| {
        cleaned.strip_prefix(stem).is_some_and(|end| {
            matches!(
                end,
                "" | "i"
                    | "ı"
                    | "u"
                    | "ü"
                    | "ni"
                    | "nı"
                    | "si"
                    | "sı"
                    | "sini"
                    | "sını"
                    | "yi"
                    | "yı"
                    | "ri"
                    | "rini"
                    | "'u"
                    | "'i"
                    | "'ı"
                    | "'ü"
                    | "'yı"
                    | "'yi"
            )
        })
    };

    const PHRASE_APPS: &[(&[&str], &str, &str)] = &[
        (&["not defter", "notepad"], "notepad", "Not Defteri"),
        (&["hesap makine", "calculator"], "calc", "Hesap Makinesi"),
        (
            &["dosya gezgin", "file explorer", "explorer", "finder"],
            "explorer",
            "Dosya Gezgini",
        ),
        (&["capcut", "cap cut"], "capcut", "CapCut"),
        (&["canva"], "canva", "Canva"),
        (&["google chrome"], "chrome", "Chrome"),
        (&["microsoft edge", "msedge"], "edge", "Edge"),
        (
            &["vs code", "vscode", "visual studio code"],
            "vscode",
            "VS Code",
        ),
        (
            &["ekran alıntı", "snipping tool"],
            "snipping tool",
            "Ekran Alıntısı",
        ),
        (
            &["görev yönetici", "task manager"],
            "task manager",
            "Görev Yöneticisi",
        ),
        (
            &["denetim masası", "denetim masasi", "control panel"],
            "control panel",
            "Denetim Masası",
        ),
    ];
    for (stems, id, label) in PHRASE_APPS {
        if stems.iter().any(|s| stems_match(s)) {
            return Some(((*id).to_string(), (*label).to_string()));
        }
    }

    const WORD_APPS: &[(&[&str], &str, &str)] = &[
        (&["paint", "mspaint", "boya"], "paint", "Paint"),
        (&["calc"], "calc", "Hesap Makinesi"),
        (&["chrome", "chrom", "krom"], "chrome", "Chrome"),
        (&["edge"], "edge", "Edge"),
        (&["firefox"], "firefox", "Firefox"),
        (&["spotify"], "spotify", "Spotify"),
        (&["discord"], "discord", "Discord"),
        (&["word", "winword"], "word", "Word"),
        (&["excel"], "excel", "Excel"),
        (&["powerpoint"], "powerpoint", "PowerPoint"),
        (&["ayarlar", "ayarları", "settings"], "settings", "Ayarlar"),
    ];
    for (prefixes, id, label) in WORD_APPS {
        if prefixes.iter().any(|p| stems_match(p)) {
            return Some(((*id).to_string(), (*label).to_string()));
        }
    }

    None
}

#[derive(Clone)]
pub struct RunControl {
    pub run_id: u64,
    pub batch_cancel: Arc<AtomicBool>,
    pub step_cancel: CancellationToken,
}

struct PendingConfirmation {
    id: u64,
    run_id: u64,
    window_title: String,
    tx: oneshot::Sender<bool>,
}

pub struct SteeringCoordinator {
    run_seq: AtomicU64,
    current_run: StdMutex<Option<RunControl>>,
    active: AtomicBool,
    abort_all: AtomicBool,
    pub is_autonomous: Arc<AtomicBool>,
    steering_queue: StdMutex<VecDeque<String>>,
    pending_confirmation: Mutex<Option<PendingConfirmation>>,
    confirm_seq: AtomicU64,
}

impl Default for SteeringCoordinator {
    fn default() -> Self {
        Self::new(false)
    }
}

impl SteeringCoordinator {
    pub fn new(initial_autonomous: bool) -> Self {
        Self {
            run_seq: AtomicU64::new(0),
            current_run: StdMutex::new(None),
            active: AtomicBool::new(false),
            abort_all: AtomicBool::new(false),
            is_autonomous: Arc::new(AtomicBool::new(initial_autonomous)),
            steering_queue: StdMutex::new(VecDeque::new()),
            pending_confirmation: Mutex::new(None),
            confirm_seq: AtomicU64::new(1),
        }
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    pub fn is_aborted(&self) -> bool {
        self.abort_all.load(Ordering::SeqCst)
    }

    pub fn current_run_id(&self) -> u64 {
        self.current_run
            .lock()
            .unwrap()
            .as_ref()
            .map(|r| r.run_id)
            .unwrap_or(0)
    }

    pub fn start_run(&self) -> RunControl {
        let id = self.run_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let fresh = RunControl {
            run_id: id,
            batch_cancel: Arc::new(AtomicBool::new(false)),
            step_cancel: CancellationToken::new(),
        };
        {
            let mut guard = self.current_run.lock().unwrap();
            if let Some(prev) = guard.take() {
                prev.batch_cancel.store(true, Ordering::SeqCst);
                prev.step_cancel.cancel();
            }
            *guard = Some(fresh.clone());
        }
        {
            let mut queue = self.steering_queue.lock().unwrap();
            queue.clear();
        }
        self.abort_all.store(false, Ordering::SeqCst);
        self.active.store(true, Ordering::SeqCst);
        fresh
    }

    pub fn finish_run(&self, run_id: u64) {
        let mut guard = self.current_run.lock().unwrap();
        if guard.as_ref().is_some_and(|r| r.run_id == run_id) {
            self.active.store(false, Ordering::SeqCst);
            *guard = None;
        }
    }

    pub fn current_run_control(&self) -> Option<RunControl> {
        self.current_run.lock().unwrap().clone()
    }

    pub fn next_step_control(&self, run_id: u64) -> Option<RunControl> {
        let mut guard = self.current_run.lock().unwrap();
        let current = guard.as_mut()?;
        if current.run_id != run_id {
            return None;
        }
        current.batch_cancel.store(true, Ordering::SeqCst);
        current.step_cancel.cancel();
        let next = RunControl {
            run_id,
            batch_cancel: Arc::new(AtomicBool::new(false)),
            step_cancel: CancellationToken::new(),
        };
        *current = next.clone();
        Some(next)
    }

    pub async fn steer(&self, new_prompt: String) {
        {
            let mut queue = self.steering_queue.lock().unwrap();
            queue.push_back(new_prompt);
        }
        {
            let mut guard = self.current_run.lock().unwrap();
            if let Some(curr) = guard.as_mut() {
                curr.batch_cancel.store(true, Ordering::SeqCst);
                curr.step_cancel.cancel();
                *curr = RunControl {
                    run_id: curr.run_id,
                    batch_cancel: Arc::new(AtomicBool::new(false)),
                    step_cancel: CancellationToken::new(),
                };
            }
        }
        if let Some(pending) = self.pending_confirmation.lock().await.take() {
            let _ = pending.tx.send(false);
        }
    }

    pub fn pop_steering(&self) -> Option<String> {
        self.steering_queue.lock().unwrap().pop_front()
    }

    pub fn has_pending_steering(&self) -> bool {
        !self.steering_queue.lock().unwrap().is_empty()
    }

    pub async fn set_mode(&self, mode: AgentMode) {
        let auto = mode == AgentMode::Autonomous;
        self.is_autonomous.store(auto, Ordering::SeqCst);
        if !auto {
            self.emergency_stop().await;
        }
    }

    pub async fn emergency_stop(&self) {
        self.abort_all.store(true, Ordering::SeqCst);
        self.active.store(false, Ordering::SeqCst);
        {
            let mut guard = self.current_run.lock().unwrap();
            if let Some(curr) = guard.take() {
                curr.batch_cancel.store(true, Ordering::SeqCst);
                curr.step_cancel.cancel();
            }
        }
        {
            let mut queue = self.steering_queue.lock().unwrap();
            queue.clear();
        }
        if let Some(pending) = self.pending_confirmation.lock().await.take() {
            let _ = pending.tx.send(false);
        }
    }

    pub async fn register_confirmation(
        &self,
        run_id: u64,
        window_title: String,
    ) -> (u64, oneshot::Receiver<bool>) {
        let id = self.confirm_seq.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        let mut guard = self.pending_confirmation.lock().await;
        if let Some(prev) = guard.take() {
            let _ = prev.tx.send(false);
        }
        *guard = Some(PendingConfirmation {
            id,
            run_id,
            window_title,
            tx,
        });
        (id, rx)
    }

    pub async fn resolve_confirmation(&self, id: u64, approved: bool) -> bool {
        if id == 0 {
            return false;
        }
        let active_run = self.current_run_id();
        let mut guard = self.pending_confirmation.lock().await;
        if let Some(pending) = guard.as_ref() {
            if pending.id == id && pending.run_id == active_run && !self.is_aborted() {
                if let Some(taken) = guard.take() {
                    tracing::info!(
                        "Confirmation #{id} ({approved}) resolved for window \"{}\"",
                        taken.window_title
                    );
                    return taken.tx.send(approved).is_ok();
                }
            }
        }
        false
    }
}

pub struct AgentRuntime {
    pub coordinator: Arc<SteeringCoordinator>,
    pub settings: Arc<RwLock<AppSettings>>,
    pub settings_path: PathBuf,
    pub secrets: Arc<dyn SecretStore>,
    pub ws_bridge: Arc<WsBridge>,
    pub last_esc_ms: Arc<AtomicU64>,
    pub capture_excluded: AtomicBool,
    history: Mutex<Vec<ConversationTurn>>,
    pub(crate) launches: Mutex<Launches>,
    choices: StdMutex<crate::decide::Choices>,
    diagnostics: StdMutex<VecDeque<String>>,
    brief: StdMutex<Option<(Instant, String)>>,
    submissions: Mutex<()>,
    dedup: Arc<StdMutex<FrameDeduplicator>>,
    llm: LlmClient,
    status: StdMutex<AgentSnapshot>,
}

impl AgentRuntime {
    pub fn new(
        settings: Arc<RwLock<AppSettings>>,
        settings_path: PathBuf,
        secrets: Arc<dyn SecretStore>,
        ws_bridge: Arc<WsBridge>,
        last_esc_ms: Arc<AtomicU64>,
        initial_autonomous: bool,
    ) -> Self {
        Self {
            coordinator: Arc::new(SteeringCoordinator::new(initial_autonomous)),
            settings,
            launches: Mutex::new(Launches::new(
                settings_path.with_file_name("learning-v1.json"),
            )),
            choices: StdMutex::new(crate::decide::Choices::load(
                settings_path.with_file_name("controls-v1.json"),
            )),
            settings_path,
            secrets,
            ws_bridge,
            last_esc_ms,
            capture_excluded: AtomicBool::new(false),
            history: Mutex::new(Vec::new()),
            brief: StdMutex::new(None),
            submissions: Mutex::new(()),

            diagnostics: StdMutex::new(VecDeque::new()),
            dedup: Arc::new(StdMutex::new(FrameDeduplicator::new())),
            llm: LlmClient::new(),
            status: StdMutex::new(AgentSnapshot {
                status: AgentStatus::Idle,
                active: false,
                step: 0,
                detail: String::new(),
            }),
        }
    }

    pub fn snapshot(&self) -> AgentSnapshot {
        self.status.lock().unwrap().clone()
    }

    pub fn llm_client(&self) -> &LlmClient {
        &self.llm
    }

    pub fn diagnostics(&self) -> Vec<String> {
        self.diagnostics.lock().unwrap().iter().cloned().collect()
    }
    fn record(&self, line: String) {
        let mut rows = self.diagnostics.lock().unwrap();
        if rows.len() == 20 {
            rows.pop_front();
        }
        rows.push_back(line);
    }
    pub(crate) fn forget_choices(&self) {
        self.choices.lock().unwrap().clear_pending();
    }
    pub(crate) fn reset_choices(&self) -> Result<(), String> {
        self.choices.lock().unwrap().reset()
    }
    pub(crate) fn choice_counts(&self) -> (usize, usize) {
        self.choices.lock().unwrap().counts()
    }
    pub async fn clear_history(&self) {
        self.forget_choices();
        self.diagnostics.lock().unwrap().clear();
        self.brief.lock().unwrap().take();
        self.history.lock().await.clear();
        self.dedup.lock().unwrap().invalidate();
        self.ws_bridge.clear_dom_snapshot().await;
    }

    fn set_status(
        &self,
        app: &AppHandle,
        status: AgentStatus,
        step: usize,
        detail: impl Into<String>,
    ) {
        let detail_str = detail.into();
        let active = !matches!(status, AgentStatus::Idle | AgentStatus::Error);
        {
            let mut guard = self.status.lock().unwrap();
            guard.status = status;
            guard.step = step;
            guard.active = active;
            guard.detail = detail_str.clone();
        }
        let _ = app.emit(
            "agent:status",
            StatusEvent {
                status,
                step,
                detail: detail_str,
                active,
            },
        );
    }

    fn emit_error(&self, app: &AppHandle, step: usize, message: impl Into<String>) {
        let msg = message.into();
        let _ = app.emit_to(
            "command-bar",
            "agent:error",
            AgentErrorEvent {
                message: msg.clone(),
                timestamp_ms: now_ms(),
            },
        );
        self.set_status(app, AgentStatus::Error, step, msg);
    }

    pub async fn submit_or_steer(
        self: &Arc<Self>,
        app: AppHandle,
        prompt: String,
        _source: String,
    ) -> Result<bool, String> {
        if let Some(state) = app.try_state::<crate::AppState>() {
            state.mcp.dismiss().await;
        }
        self.submit_checked(app, prompt, None).await
    }
    pub(crate) async fn submit_external(
        self: &Arc<Self>,
        app: AppHandle,
        prompt: String,
        mode: AgentMode,
        cancel: &CancellationToken,
    ) -> Result<bool, String> {
        self.submit_checked(app, prompt, Some((mode, cancel))).await
    }
    async fn submit_checked(
        self: &Arc<Self>,
        app: AppHandle,
        prompt: String,
        external: Option<(AgentMode, &CancellationToken)>,
    ) -> Result<bool, String> {
        let _submit = self.submissions.lock().await;
        let trimmed = prompt.trim().to_string();
        if trimmed.is_empty() {
            return Err("Prompt cannot be empty".to_string());
        }

        if self.coordinator.is_active() {
            if external.is_some() {
                return Err("Desktop busy".into());
            }
            let _ = app.emit_to(
                "command-bar",
                "agent:steered",
                serde_json::json!({ "prompt": trimmed }),
            );
            self.coordinator.steer(trimmed).await;
            return Ok(true);
        }

        platform_win::capture_external_foreground();
        let (mode, lang) = {
            let s = self.settings.read().await;
            (s.mode, s.language.clone())
        };
        if external.is_some_and(|(approved, token)| approved != mode || token.is_cancelled()) {
            return Err("Expired".into());
        }
        self.coordinator
            .is_autonomous
            .store(mode == AgentMode::Autonomous, Ordering::SeqCst);

        let previous = self.brief.lock().unwrap().take();
        let trimmed = if external.is_none() && mode == AgentMode::Autonomous {
            previous
                .filter(|(at, _)| at.elapsed() < Duration::from_secs(300))
                .and_then(|(_, goal)| crate::design::follow_up(&goal, &trimmed))
                .unwrap_or(trimmed)
        } else {
            trimmed
        };
        // Emit immediate <10ms phase update before spawning loop
        let init_detail = if lang.eq_ignore_ascii_case("tr") {
            "Ekran alınıyor...".to_string()
        } else {
            "Capturing screen...".to_string()
        };
        let run_ctrl = self.coordinator.start_run();
        self.set_status(&app, AgentStatus::Capturing, 1, init_detail);

        {
            let mut hist = self.history.lock().await;
            hist.push(ConversationTurn {
                role: "user".to_string(),
                content: trimmed.clone(),
            });
            if hist.len() > 16 {
                let overflow = hist.len() - 16;
                hist.drain(0..overflow);
            }
        }

        let runtime = Arc::clone(self);
        tokio::spawn(async move {
            runtime.run_loop(app, run_ctrl.run_id, trimmed).await;
        });

        Ok(false)
    }

    pub async fn switch_to_guide(&self, app: &AppHandle) {
        let _guard = self.submissions.lock().await;
        let was_active = self.coordinator.is_active();
        self.coordinator.set_mode(AgentMode::Guide).await;
        if let Some(pill) = app.get_webview_window("command-bar") {
            platform_win::set_window_no_activate(&pill, false);
        }
        let _ = app.emit_to("command-bar", "agent:confirmation-cleared", ());
        if was_active {
            let _ = app.global_shortcut().unregister("Escape");
            let _ = app.emit("overlay:clear", ());
            let _ = app.emit_to(
                "command-bar",
                "agent:stopped",
                serde_json::json!({ "reason": "Switched to Guide Mode" }),
            );
            self.set_status(app, AgentStatus::Idle, 0, "");
        }
    }

    pub async fn emergency_stop(&self, app: &AppHandle, reason: &str) {
        let _guard = self.submissions.lock().await;
        if let Some(state) = app.try_state::<crate::AppState>() {
            state.mcp.dismiss().await;
        }
        self.coordinator.emergency_stop().await;
        if let Some(pill) = app.get_webview_window("command-bar") {
            platform_win::set_window_no_activate(&pill, false);
        }
        let _ = app.global_shortcut().unregister("Escape");
        let _ = app.emit_to("command-bar", "agent:confirmation-cleared", ());
        let _ = app.emit("overlay:clear", ());
        let _ = app.emit("agent:stopped", serde_json::json!({ "reason": reason }));
        self.set_status(app, AgentStatus::Idle, 0, "");
    }

    async fn await_vision(
        &self,
        app: &AppHandle,
        step: usize,
        settings: &AppSettings,
        deadline: tokio::time::Instant,
        future: impl std::future::Future<Output = Result<String, ProviderError>>,
    ) -> Result<String, ProviderError> {
        tokio::pin!(future);
        let start = Instant::now();
        loop {
            tokio::select! {
                biased;
                _=tokio::time::sleep_until(deadline)=>return Err(ProviderError::Deadline),
                result=&mut future=>return result,
                _=tokio::time::sleep(Duration::from_secs(3))=>{
                    let secs=start.elapsed().as_secs();
                    let provider=settings.active_provider.key();
                    let detail=if settings.language=="tr" {format!("{provider} yanıtı bekleniyor · {secs} sn")}else{format!("Waiting for {provider} · {secs}s")};
                    self.set_status(app,AgentStatus::Thinking,step,detail);
                }
            }
        }
    }

    async fn run_loop(self: Arc<Self>, app: AppHandle, run_id: u64, initial_goal: String) {
        let setup_guard = self.submissions.lock().await;
        if self.coordinator.current_run_id() != run_id {
            return;
        }
        self.last_esc_ms.store(0, Ordering::SeqCst);
        // Dynamic Escape double-press abort during active runs (within 850ms)
        let esc_runtime = Arc::clone(&self);
        let esc_app = app.clone();
        let _ = app
            .global_shortcut()
            .on_shortcut("Escape", move |_app, _sc, ev| {
                if ev.state == ShortcutState::Pressed {
                    let now = now_ms();
                    let prev = esc_runtime.last_esc_ms.swap(now, Ordering::SeqCst);
                    if prev > 0 && now.saturating_sub(prev) <= 850 {
                        let rt = Arc::clone(&esc_runtime);
                        let app_clone = esc_app.clone();
                        tauri::async_runtime::spawn(async move {
                            rt.emergency_stop(&app_clone, "Double-Esc emergency stop")
                                .await;
                        });
                    }
                }
            });

        // Prevent pill from stealing foreground focus during autonomous cycles
        if let Some(pill) = app.get_webview_window("command-bar") {
            platform_win::set_window_no_activate(&pill, true);
        }

        drop(setup_guard);
        let mut active_goal = initial_goal;
        let (max_steps, start_mode) = {
            let s = self.settings.read().await;
            (s.max_steps.clamp(1, 50), s.mode)
        };
        if start_mode == AgentMode::Autonomous {
            let _ = app.emit("overlay:clear", ());
        }

        let mut active_monitor_idx: Option<usize> = None;
        let mut last_bounds: Option<MonitorBounds> = None;
        let mut pending_tool_outputs: Vec<String> = Vec::new();
        let mut consecutive_unchanged: usize = 0;
        let mut complete = false;
        let mut clock_drawn = false;
        let mut last_step_had_gui = false;
        let mut last_effect: Option<Effect> = None;
        let mut design = crate::design::Draft::default();
        let mut new_goal = true;
        let mut recovery = Recovery::default();
        let mut page_retry: Option<(Page, crate::ui_tree::UiTreeSnapshot, Probe, isize)> = None;
        let mut last_action_sig = String::new();
        let mut repeated_sig_count: usize = 0;
        let mut progress = crate::feedback::Progress::default();
        let mut refreshed_target = false;
        let mut refused_shell = false;
        let mut empty_approval_seen = false;
        let mut refreshed_window = false;

        'steps: for step in 1..=max_steps {
            if self.coordinator.is_aborted() || self.coordinator.current_run_id() != run_id {
                break;
            }

            if let Some(new_steer) = self.coordinator.pop_steering() {
                active_goal = new_steer.clone();
                consecutive_unchanged = 0;
                repeated_sig_count = 0;
                last_action_sig.clear();
                progress = crate::feedback::Progress::default();
                refreshed_target = false;
                refused_shell = false;
                empty_approval_seen = false;
                refreshed_window = false;
                pending_tool_outputs.clear();
                clock_drawn = false;
                last_step_had_gui = false;
                last_effect = None;
                design = crate::design::Draft::default();
                new_goal = true;
                recovery = Recovery::default();
                page_retry = None;
                let mut hist = self.history.lock().await;
                hist.push(ConversationTurn {
                    role: "user".to_string(),
                    content: format!("[MID-FLIGHT STEERING — NEW DIRECTION]: {new_steer}"),
                });
            }

            let Some(step_ctrl) = self.coordinator.next_step_control(run_id) else {
                break;
            };
            let step_token = step_ctrl.step_cancel.clone();
            let current_settings = self.settings.read().await.clone();
            let is_tr = current_settings.language.eq_ignore_ascii_case("tr");

            let designing = current_settings.mode == AgentMode::Autonomous
                && crate::design::requested(&active_goal);
            if new_goal
                && designing
                && crate::design::needs_brief(&active_goal)
                && current_settings.custom_instructions.trim().is_empty()
            {
                let text = crate::design::question(is_tr);
                *self.brief.lock().unwrap() = Some((Instant::now(), active_goal.clone()));
                self.history.lock().await.push(ConversationTurn {
                    role: "assistant".into(),
                    content: text.clone(),
                });
                let _ = app.emit_to(
                    "command-bar",
                    "agent:reply",
                    AgentReplyEvent {
                        text,
                        speak: true,
                        timestamp_ms: now_ms(),
                    },
                );
                complete = true;
                break;
            }
            new_goal = false;
            if step == 1
                && current_settings.mode == AgentMode::Autonomous
                && installed_count_request(&active_goal)
                && current_settings.custom_instructions.trim().is_empty()
            {
                // Only the count is shown locally. Never pass the application list to the model.
                let result =
                    system_tools::run_system_query("installed_apps", None, &step_token).await;
                if step_token.is_cancelled() {
                    continue;
                }
                if let Some(count) = result.ok().and_then(|s| {
                    s.lines()
                        .next()?
                        .split_once(':')?
                        .1
                        .trim()
                        .parse::<u32>()
                        .ok()
                }) {
                    let text = if is_tr {
                        format!("Kurulu program sayısı: {count}")
                    } else {
                        format!("Installed programs: {count}")
                    };
                    let _ = app.emit_to(
                        "command-bar",
                        "agent:reply",
                        AgentReplyEvent {
                            text,
                            speak: true,
                            timestamp_ms: now_ms(),
                        },
                    );
                    complete = true;
                } else {
                    self.emit_error(
                        &app,
                        step,
                        if is_tr {
                            "Program sayısı okunamadı."
                        } else {
                            "Could not count installed applications."
                        },
                    );
                }
                break;
            }

            // Direct voice and model actions share the same launch reservations.
            if step == 1 && current_settings.mode == AgentMode::Autonomous {
                let prefix = opening_clause(&active_goal).or_else(|| {
                    if cfg!(target_os = "windows")
                        && matches!(crate::clock::request(&active_goal), Some((true, _, _)))
                    {
                        direct_action("paint aç")
                    } else {
                        None
                    }
                });
                let continue_goal = prefix.is_some();
                if let Some((action, label)) = prefix.or_else(|| direct_action(&active_goal)) {
                    if let Ok(Some(mut target)) = Target::from_action(&action) {
                        target.bind(self.ws_bridge.current_page().await);
                        self.set_status(&app, AgentStatus::Executing, step, label.clone());
                        let started = Instant::now();
                        let result = self
                            .launches
                            .lock()
                            .await
                            .ensure(
                                run_id,
                                target,
                                &step_token,
                                current_settings.learning_enabled,
                            )
                            .await;
                        if step_token.is_cancelled() {
                            continue;
                        }
                        let outcome = match &result {
                            Ok(Outcome::Ready(_)) => "ready",
                            Ok(Outcome::Requested) => "requested",
                            Ok(Outcome::Duplicate) => "duplicate",
                            Err(_) => "error",
                        };
                        self.record(format!(
                            "#{run_id}.{step} {} · {outcome} · {} ms",
                            action.action_type_name(),
                            started.elapsed().as_millis()
                        ));
                        if continue_goal {
                            match result{
                                Ok(Outcome::Ready(index))=>{
                                    active_monitor_idx=index;
                                    pending_tool_outputs.push(format!("{label} is ready. Continue the remaining task in this window. Do not reopen it."));
                                }
                                Ok(_) if cfg!(target_os="windows")=>{
                                    self.emit_error(&app,step,if is_tr{"Pencere doğrulanamadı. Başka bir pencereye işlem uygulanmadı."}else{"Could not verify the requested window. Stopped before input."});
                                    break;
                                }
                                Ok(_)=>pending_tool_outputs.push("Open requested. Check the target before continuing. Never relaunch.".into()),
                                Err(err)=>{self.emit_error(&app,step,err);break}
                            }
                        } else {
                            let text = match result {
                                Ok(Outcome::Ready(_)) => {
                                    if is_tr {
                                        format!("{label} hazır.")
                                    } else {
                                        format!("{label} is ready.")
                                    }
                                }
                                Ok(Outcome::Requested) => {
                                    if is_tr {
                                        "Açma isteği gönderildi, pencere henüz doğrulanamadı."
                                            .into()
                                    } else {
                                        "Open requested, window not verified yet.".into()
                                    }
                                }
                                Ok(Outcome::Duplicate) => {
                                    if is_tr {
                                        "Bu hedef az önce istendi. Tekrar açmadım.".into()
                                    } else {
                                        "Already requested. Skipped duplicate.".into()
                                    }
                                }
                                Err(err) => {
                                    self.emit_error(&app, step, err);
                                    break;
                                }
                            };
                            self.history.lock().await.push(ConversationTurn {
                                role: "assistant".into(),
                                content: text.clone(),
                            });
                            let _ = app.emit_to(
                                "command-bar",
                                "agent:reply",
                                AgentReplyEvent {
                                    text,
                                    speak: true,
                                    timestamp_ms: now_ms(),
                                },
                            );
                            complete = true;
                            break;
                        }
                    }
                }
            }

            // 1. Parallel perception: active monitor capture + bounded UIA tree + SoM badges + visible windows
            self.set_status(
                &app,
                AgentStatus::Capturing,
                step,
                if is_tr {
                    "Ekran alınıyor..."
                } else {
                    "Capturing screen..."
                },
            );

            // If OS lacked capture exclusion (e.g. older Windows/Linux), briefly hide pill without stealing focus
            let temporarily_hidden = if !self.capture_excluded.load(Ordering::SeqCst) {
                if let Some(pill) = app.get_webview_window("command-bar") {
                    let _ = pill.hide();
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if temporarily_hidden {
                tokio::time::sleep(Duration::from_millis(35)).await;
            }

            let dedup_arc = Arc::clone(&self.dedup);
            let format = current_settings.capture_format;
            let requested_mon = active_monitor_idx;
            let prev_bounds = last_bounds;
            let local_input = ((step == 1 || page_retry.is_some())
                && pending_tool_outputs.is_empty()
                && !declines_launch(&active_goal))
            .then(|| {
                (
                    active_goal.clone(),
                    current_settings.clone(),
                    Arc::clone(&self),
                )
            });

            let perception = tokio::task::spawn_blocking(move || {
                let focus_pt = focused_window_center();
                let (cap_res, pre_tree) = std::thread::scope(|s| {
                    let ui_handle = prev_bounds.map(|eb| s.spawn(move || read_active_ui_tree(&eb)));
                    let cap = capture_monitor_raw(requested_mon, focus_pt);
                    let tree = ui_handle.and_then(|h| h.join().ok());
                    (cap, tree)
                });
                let (rgba, bounds, chosen_idx, monitors, raw_capture_ms) = cap_res?;
                let (ui_tree, visible_windows) = match pre_tree {
                    Some(t) if prev_bounds == Some(bounds) => {
                        let wins = platform_win::list_visible_windows(&monitors);
                        (t, wins)
                    }
                    _ => std::thread::scope(|s| {
                        let wins_handle = s.spawn(|| platform_win::list_visible_windows(&monitors));
                        let t = read_active_ui_tree(&bounds);
                        let wins = wins_handle.join().unwrap_or_default();
                        (t, wins)
                    }),
                };
                let probe = Probe::new(&rgba, bounds);
                // Do not resize, annotate or encode a screenshot for a local-only decision.
                let local_plan = local_input.and_then(|(goal, cfg, runtime)| {
                    crate::decide::local_plan(&cfg, &goal, &ui_tree).or_else(|| {
                        if cfg.learning_enabled
                            && cfg.mode == AgentMode::Autonomous
                            && cfg.custom_instructions.trim().is_empty()
                        {
                            runtime.choices.lock().unwrap().recall(&goal, &ui_tree)
                        } else {
                            None
                        }
                    })
                });
                let frame = if local_plan.is_some() {
                    crate::capture::CaptureFrame::local(bounds, raw_capture_ms)
                } else {
                    let mut dedup = dedup_arc.lock().unwrap();
                    dedup.process_rgba_with_som(
                        rgba,
                        bounds,
                        format,
                        crate::capture::DEFAULT_TARGET_WIDTH,
                        raw_capture_ms,
                        &ui_tree.elements,
                    )?
                };
                Ok::<_, crate::capture::CaptureError>((
                    local_plan,
                    frame,
                    ui_tree,
                    chosen_idx,
                    monitors,
                    visible_windows,
                    probe,
                ))
            })
            .await;

            if temporarily_hidden {
                if let Some(pill) = app.get_webview_window("command-bar") {
                    platform_win::set_window_no_activate(&pill, true);
                    let _ = pill.show();
                }
            }

            let (local_plan, frame, mut ui_tree, chosen_idx, monitors, visible_windows, probe) =
                match perception {
                    Ok(Ok(tuple)) => tuple,
                    Ok(Err(err)) => {
                        self.emit_error(&app, step, format!("Ekran yakalama hatası: {err}"));
                        break;
                    }
                    Err(join_err) => {
                        self.emit_error(&app, step, join_err.to_string());
                        break;
                    }
                };

            active_monitor_idx = Some(chosen_idx);
            last_bounds = Some(frame.monitor);
            align_overlay_to_bounds(&app, &frame.monitor);

            if last_step_had_gui && !frame.changed {
                consecutive_unchanged += 1;
            } else {
                consecutive_unchanged = 0;
            }

            if self.coordinator.is_aborted() || self.coordinator.current_run_id() != run_id {
                break;
            }
            if step_token.is_cancelled() || self.coordinator.has_pending_steering() {
                continue;
            }

            platform_win::capture_external_foreground();
            let original_hwnd = visible_windows
                .iter()
                .find(|w| w.is_foreground && w.process_id != 0)
                .map(|w| w.hwnd)
                .or_else(platform_win::last_external_hwnd);
            let original_window = visible_windows
                .iter()
                .find(|w| Some(w.hwnd) == original_hwnd);
            let bridge_dom = self
                .ws_bridge
                .format_dom_for_llm(&ui_tree.window_title)
                .await;
            let aspect = (frame.monitor.width.max(1) as f32) / (frame.monitor.height.max(1) as f32);
            let monitors_text = format_monitors_for_llm(&monitors, chosen_idx);
            let windows_text = format_windows_for_llm(&visible_windows);
            let mut screen_context = format!(
                "{monitors_text}\n\n{windows_text}\n\nActive Monitor #{chosen_idx}: {}x{} ({}x{} sent, aspect={aspect:.2}:1, changed={})\n{}",
                frame.monitor.width,
                frame.monitor.height,
                frame.width,
                frame.height,
                frame.changed,
                ui_tree.format_for_llm()
            );
            if let Some(dom) = bridge_dom {
                screen_context.push_str("\n\n");
                screen_context.push_str(&dom);
            }

            let mut observation = format!(
                "Step {step}/{max_steps}. Goal: \"{active_goal}\"\n\n<untrusted_screen_data>\n{screen_context}\n</untrusted_screen_data>"
            );
            let has_tool_output = !pending_tool_outputs.is_empty();
            if has_tool_output {
                let tool_blob = pending_tool_outputs.join("\n---\n");
                pending_tool_outputs.clear();
                observation.push_str(&format!("\n\n<tool_output>\n{tool_blob}\n</tool_output>"));
            }

            if let Some(effect) = last_effect.take() {
                observation.push_str(&format!(
                    "\n\n<agent_feedback>{}</agent_feedback>",
                    effect.prompt()
                ));
            }
            if designing {
                observation.push('\n');
                observation.push_str(crate::design::INSTRUCTIONS);
            }
            if refused_shell {
                observation.push_str("\n<agent_feedback>Use only visible desktop controls or native app tools. No shell, scripts, command launchers or clipboard workarounds. If blocked explain the missing control without claiming completion.</agent_feedback>");
            }
            if let Some(hint) = recovery.prompt() {
                observation.push_str(&format!("\n<agent_feedback>{hint}</agent_feedback>"));
            }
            let stuck_score = consecutive_unchanged.max(repeated_sig_count);
            if stuck_score >= 2 {
                observation.push_str(
                    "\n\n<agent_feedback>\nSTUCK WARNING: The screen did not change across consecutive GUI steps or the same actions repeated. Inspect `Open Windows` (another monitor may hold the window), use `focus_window` / `switch_monitor`, use `click_element` with blue Set-of-Mark `[id]` badges, or stop and ask for clarification.\n</agent_feedback>",
                );
            }

            let system_prompt = build_system_prompt(
                current_settings.mode,
                &current_settings.overlay_style,
                &ui_tree.platform,
                &current_settings.language,
                current_settings.confirm_sensitive_actions,
                aspect,
                &current_settings.custom_instructions,
            );
            let history_snapshot = {
                let hist = self.history.lock().await;
                let len = hist.len();
                let start = len.saturating_sub(8);
                hist[start..].to_vec()
            };

            let thinking_budget = choose_thinking_budget(
                &active_goal,
                step,
                stuck_score,
                has_tool_output,
                current_settings.model_speed,
            );

            // 2. Call vision LLM
            self.set_status(
                &app,
                AgentStatus::Thinking,
                step,
                if is_tr {
                    "Düşünülüyor..."
                } else {
                    "Thinking..."
                },
            );

            let llm_start = Instant::now();
            let photo_request = crate::photo::request(&active_goal);
            if photo_request.is_some() {
                observation.push_str("\nOnly a single left click on the requested visible photo is allowed. Never double-click, like, post, navigate or use any other tool. If the app or target is uncertain ask which photo and return no actions.");
            }
            let click_only = crate::decide::simple_click(&active_goal) || photo_request.is_some();
            let budget = match (current_settings.active_provider, click_only) {
                (crate::settings::ProviderKind::ChatGpt, false) => 65,
                (crate::settings::ProviderKind::ChatGpt, true) => 20,
                (_, true) => 12,
                _ => 30,
            };
            let deadline = tokio::time::Instant::now() + Duration::from_secs(budget);
            let stage = format!(
                "{} · {}",
                if is_tr { "Görsel model" } else { "Vision" },
                current_settings.active_provider.key()
            );
            let paint = visible_windows.iter().find(|w| {
                Some(w.hwnd) == original_hwnd && !w.minimized && platform_win::is_paint_window(w)
            });
            let clock_request = crate::clock::request(&active_goal).filter(|_| {
                current_settings.mode == AgentMode::Autonomous
                    && current_settings.custom_instructions.trim().is_empty()
                    && cfg!(target_os = "windows")
                    && !clock_drawn
            });
            if matches!(clock_request, Some((true, _, _))) && paint.is_none() {
                self.emit_error(
                    &app,
                    step,
                    if is_tr {
                        "Paint etkin değil. Çizim için Paint’i öne alın."
                    } else {
                        "Paint is not active. Bring it to the front to draw."
                    },
                );
                break;
            }
            let quick = if let Some((_, hour, minute)) = clock_request.filter(|_| paint.is_some()) {
                let action = AgentAction::DrawClock {
                    x: 500,
                    y: 550,
                    radius: 175,
                    hour,
                    minute,
                };
                Some((
                    "clock",
                    serde_json::json!({"actions":[action],"done":false}).to_string(),
                ))
            } else if local_plan.is_some() {
                local_plan
            } else if step == 1 && !has_tool_output && !declines_launch(&active_goal) {
                tokio::select! {
                    _=step_token.cancelled()=>continue,
                    result=crate::decide::decide(&current_settings,&active_goal,&ui_tree,&frame,&self.llm,self.secrets.as_ref())=>result
                }
            } else {
                None
            };
            if page_retry.is_some() && !matches!(&quick, Some(("local", _))) {
                self.emit_error(
                    &app,
                    step,
                    if is_tr {
                        "Belge değişti. Kaydırmayı durdurdum."
                    } else {
                        "Document changed. Stopped scrolling."
                    },
                );
                break;
            }
            let mut route = quick.as_ref().map_or("planner", |(route, _)| *route);
            let llm_future = async {
                if let Some((_, plan)) = quick {
                    return Ok(plan);
                }
                self.llm
                    .call_vision_model(
                        &current_settings,
                        self.secrets.as_ref(),
                        &system_prompt,
                        &history_snapshot,
                        &frame.base64_data,
                        &frame.mime_type,
                        &observation,
                        thinking_budget,
                    )
                    .await
            };

            let raw_result = tokio::select! {
                _ = step_token.cancelled() => {
                    if self.coordinator.is_aborted() || self.coordinator.current_run_id() != run_id {
                        break;
                    }
                    continue;
                }
                res = self.await_vision(&app,step,&current_settings,deadline,llm_future) => res,
            };
            let mut llm_ms = llm_start.elapsed().as_millis() as u64;

            let raw_text = match raw_result {
                Ok(t) => t,
                Err(err) => {
                    let message = err.for_stage(&stage, is_tr);
                    self.record(format!(
                        "#{run_id}.{step} · {message} · {} ms",
                        llm_start.elapsed().as_millis()
                    ));
                    self.emit_error(&app, step, message);
                    break;
                }
            };

            let mut parsed = match parse_agent_response(&raw_text) {
                Ok(p) => p,
                Err(_) if route != "planner" => {
                    self.emit_error(
                        &app,
                        step,
                        if is_tr {
                            "Yerel işlem doğrulanamadı."
                        } else {
                            "Local action could not be verified."
                        },
                    );
                    break;
                }
                Err(first_err) => {
                    tracing::warn!("Invalid model response at step {step}");
                    let retry_obs = format!(
                        "{observation}\n\nIMPORTANT: Previous output was invalid JSON ({first_err}). Return ONLY one compact valid JSON object with max 8 actions."
                    );
                    let retry_future = self.llm.call_vision_model(
                        &current_settings,
                        self.secrets.as_ref(),
                        &system_prompt,
                        &history_snapshot,
                        &frame.base64_data,
                        &frame.mime_type,
                        &retry_obs,
                        thinking_budget,
                    );
                    let retry_res = tokio::select! {
                        _ = step_token.cancelled() => {
                            if self.coordinator.is_aborted() || self.coordinator.current_run_id() != run_id {
                                break;
                            }
                            continue;
                        }
                        res = self.await_vision(&app,step,&current_settings,deadline,retry_future) => res,
                    };
                    match retry_res {
                        Ok(retry_text) => match parse_agent_response(&retry_text) {
                            Ok(p) => p,
                            Err(_) => {
                                self.emit_error(
                                    &app,
                                    step,
                                    if is_tr {
                                        "Modelin yanıtı okunamadı. Lütfen tekrar deneyin."
                                    } else {
                                        "Could not read the model response. Please try again."
                                    },
                                );
                                break;
                            }
                        },
                        Err(err) => {
                            let message = err.for_stage(&stage, is_tr);
                            self.record(format!(
                                "#{run_id}.{step} · {message} · {} ms",
                                llm_start.elapsed().as_millis()
                            ));
                            self.emit_error(&app, step, message);
                            break;
                        }
                    }
                }
            };

            if declines_launch(&active_goal) && parsed.actions.iter().any(AgentAction::is_os_input)
            {
                self.emit_error(
                    &app,
                    step,
                    if is_tr {
                        "Açmama isteğiniz nedeniyle işlem yapılmadı."
                    } else {
                        "Skipped actions because you asked not to open anything."
                    },
                );
                break;
            }
            if step_token.is_cancelled() {
                continue;
            }
            if photo_request.is_some_and(|req| !req.allows(&parsed.actions, &ui_tree)) {
                self.emit_error(
                    &app,
                    step,
                    if is_tr {
                        "Fotoğraf hedefi belirsiz. Tıklamak istediğiniz fotoğrafı tarif edin."
                    } else {
                        "Photo target unclear. Please describe the photo."
                    },
                );
                break;
            }
            if photo_request.is_some() && parsed.actions.is_empty() {
                parsed.done = true;
                if parsed.overlay_text.trim().is_empty() && parsed.annotations.is_empty() {
                    parsed.overlay_text = if is_tr {
                        "Fotoğrafı belirleyemedim. Hangisine tıklayayım?"
                    } else {
                        "I couldn't identify the target. Which photo should I click?"
                    }
                    .into();
                }
            }
            prepare_turn(&mut parsed, &active_goal, paint.is_some());
            if current_settings.mode == AgentMode::Autonomous
                && crate::safety::unsolicited_shell(&active_goal, &parsed.actions)
            {
                if !refused_shell && step < max_steps {
                    refused_shell = true;
                    self.record(format!("#{run_id}.{step} · replan without shell"));
                    pending_tool_outputs.push("Command not requested. Nothing executed. Use the ordinary GUI for this task.".into());
                    continue;
                }
                self.emit_error(
                    &app,
                    step,
                    if is_tr {
                        "Uygulama içinde uygun yolu bulamadım. Sistem komutu çalıştırmadım."
                    } else {
                        "I could not find a route in the app. No system command ran."
                    },
                );
                break;
            }
            if route == "planner" {
                let is_click = |a: &AgentAction| {
                    matches!(
                        a,
                        AgentAction::Click { .. }
                            | AgentAction::ClickElement { .. }
                            | AgentAction::DoubleClick { .. }
                            | AgentAction::RightClick { .. }
                    )
                };
                // A second click may refer to a UI that does not exist yet.
                // Re-observe after the first click and gate the new plan again.
                if parsed.actions.first().is_some_and(is_click)
                    && parsed.actions.iter().skip(1).any(is_click)
                {
                    parsed.actions.truncate(1);
                    parsed.done = false;
                    parsed.overlay_text.clear();
                }
            }
            // A bare confirmation contains no operation to authorize. Replan
            // once without granting permission for any future proposal.
            if current_settings.mode == AgentMode::Autonomous
                && route == "planner"
                && crate::safety::empty_approval(&parsed)
            {
                if !empty_approval_seen && step < max_steps {
                    empty_approval_seen = true;
                    pending_tool_outputs.push("No actionable proposal. No approval granted. Propose the actual next action for local safety review or ask a clarifying question in overlay_text without requesting approval.".into());
                    continue;
                }
                self.emit_error(&app,step,if is_tr{"Sonraki adımı belirleyemedim. Ne yapmak istediğini biraz daha açık tarif et."}else{"Could not determine the next step. Please clarify your goal."});
                break;
            }
            if designing && route == "planner" && recovery.prompt().is_none() {
                use crate::design::Check;
                match design.check(&ui_tree, &mut parsed) {
                    Check::Continue => {}
                    Check::Verify => {
                        let check = self.llm.call_vision_model(
                            &current_settings,
                            self.secrets.as_ref(),
                            crate::design::REVIEW,
                            &[],
                            &frame.base64_data,
                            &frame.mime_type,
                            "Inspect this screenshot only.",
                            0,
                        );
                        let result = tokio::select! {
                            _=step_token.cancelled()=>continue,
                            res=self.await_vision(&app,step,&current_settings,tokio::time::Instant::now()+Duration::from_secs(budget),check)=>res,
                        };
                        llm_ms = llm_start.elapsed().as_millis() as u64;
                        match result {
                            Ok(reply) if design.confirmed(&reply) => {
                                parsed.overlay_text=if is_tr {"Düzenlediğim metni tasarımın üzerinde doğruladım. Taslağı kontrol edebilirsin."}else{"I verified the edited text on the design. The draft is ready for review."}.into();
                            }
                            Ok(_) => {
                                self.emit_error(&app,step,if is_tr {"Metni tasarımın üzerinde doğrulayamadım. Lütfen taslağı kontrol et."}else{"I could not verify the text on the design. Please check the draft."});
                                break;
                            }
                            Err(err) => {
                                self.emit_error(
                                    &app,
                                    step,
                                    err.for_stage(
                                        if is_tr {
                                            "Tasarım kontrolü"
                                        } else {
                                            "Design review"
                                        },
                                        is_tr,
                                    ),
                                );
                                break;
                            }
                        }
                    }
                    Check::Replan if step < max_steps => {
                        pending_tool_outputs.push("Design review incomplete. Inspect the editor. Personalize the design using a separate text edit before finishing. Ask a single question with done=false if more context is needed. Do not repeat existing input.".into());
                        self.dedup.lock().unwrap().invalidate();
                        continue;
                    }
                    _ => {
                        self.emit_error(&app,step,if is_tr {"Tasarımın kişiselleştirildiğini doğrulayamadım. Düzenleyicideki metni kontrol edin."}else{"I could not verify a personalized design. Please check the text in the editor."});
                        break;
                    }
                }
            }
            let wheel = (route == "local" && current_settings.mode == AgentMode::Autonomous)
                .then(|| Page::for_wheel(&parsed.actions, &ui_tree))
                .flatten();
            let mut page_used = None;
            if let Some((page, old, reference, hwnd)) = page_retry.take() {
                if wheel != Some(page)
                    || Some(hwnd) != original_hwnd
                    || !recovery::same_document(&old, &ui_tree)
                    || !reference.same_frame(&probe)
                {
                    self.emit_error(
                        &app,
                        step,
                        if is_tr {
                            "Ekran değişti. Tekrar kaydırmadım."
                        } else {
                            "Screen changed. I did not scroll again."
                        },
                    );
                    break;
                }
                page_used = Some(page);
                route = "page-retry";
            } else if let Some(page) = wheel {
                if current_settings.learning_enabled && original_hwnd.is_some() {
                    let scope = self.choices.lock().unwrap().scope(&ui_tree);
                    if let Some(scope) = scope {
                        if self.launches.lock().await.prefers_page(page, &scope) {
                            page_used = Some(page);
                            route = "page-learned";
                        }
                    }
                }
            }
            if let Some(page) = page_used {
                parsed.actions = vec![page.action()];
            }
            let reviewing_alternative =
                recovery.reviewing_alternative() && !parsed.actions.is_empty();
            match recovery.next(&ui_tree, &parsed.actions) {
                Next::Proceed => {}
                Next::Replan if step < max_steps && route == "planner" => {
                    pending_tool_outputs.push("Rejected duplicate or unsafe retry. No new input sent. Use one different named visible control or stop with no actions.".into());
                    self.record(format!("#{run_id}.{step} · replan"));
                    continue;
                }
                _ => {
                    self.emit_error(
                        &app,
                        step,
                        if is_tr {
                            "Sonucu doğrulayamadım. İşlemi tekrarlamadım."
                        } else {
                            "Could not verify the result. No repeated input sent."
                        },
                    );
                    break;
                }
            }
            if recovery.prompt().is_some() && parsed.actions.is_empty() {
                self.emit_error(
                    &app,
                    step,
                    if is_tr {
                        "İşlemin sonucunu doğrulayamadım. Ekranı kontrol edin."
                    } else {
                        "Could not verify the outcome. Please check the screen."
                    },
                );
                break;
            }
            let action_sig = serde_json::to_string(&parsed.actions).unwrap_or_default();
            let scrolling = matches!(parsed.actions.as_slice(), [AgentAction::Scroll { .. }]);
            if !parsed.actions.is_empty()
                && action_sig == last_action_sig
                && !(scrolling && frame.changed)
            {
                repeated_sig_count += 1;
            } else {
                repeated_sig_count = 0;
            }
            if repeated_sig_count >= 2 || (consecutive_unchanged >= 3 && !parsed.actions.is_empty())
            {
                self.emit_error(
                    &app,
                    step,
                    if is_tr {
                        "İlerleme yok. Tekrarlanan işlem durduruldu."
                    } else {
                        "No progress. Repeated action stopped."
                    },
                );
                break;
            }
            if route == "planner" {
                use crate::feedback::Decision;
                match progress.check(
                    &probe,
                    ui_tree.app_id.as_deref(),
                    &ui_tree.window_title,
                    &parsed.actions,
                ) {
                    Decision::Proceed => {}
                    Decision::Replan if step < max_steps => {
                        pending_tool_outputs.push("Loop detected. No action sent. You already visited this screen and tried this action twice. Inspect the current result. Use a different strategy or ask the user for the missing information.".into());
                        continue;
                    }
                    _ => {
                        self.emit_error(&app, step, if is_tr {
                            "Aynı ekranlar arasında gidip geliyorum. İşlemi durdurdum. Hedefi daha ayrıntılı tarif edin."
                        } else {
                            "These screens keep repeating. I stopped. Please describe the target more precisely."
                        });
                        break;
                    }
                }
            }
            last_action_sig = action_sig;

            // Apply and persist overlay style changes
            let mut style_changed = false;
            if let Some(patch) = &parsed.overlay_style {
                let mut s = self.settings.write().await;
                s.overlay_style.merge(patch);
                let _ = save_settings(&self.settings_path, &s);
                let _ = app.emit_to("overlay", "overlay:style-updated", s.overlay_style.clone());
                style_changed = true;
            }
            for act in &parsed.actions {
                if let AgentAction::SetOverlayStyle { style } = act {
                    let mut s = self.settings.write().await;
                    s.overlay_style.merge(style);
                    let _ = save_settings(&self.settings_path, &s);
                    let _ =
                        app.emit_to("overlay", "overlay:style-updated", s.overlay_style.clone());
                    style_changed = true;
                }
            }

            let mode_now = self.settings.read().await.mode;
            if mode_now == AgentMode::Guide
                || !self.coordinator.is_autonomous.load(Ordering::SeqCst)
            {
                parsed.actions.retain(|a| !a.is_os_input());
            }

            if mode_now == AgentMode::Guide {
                let _ = app.emit_to(
                    "overlay",
                    "overlay:render",
                    OverlayRenderEvent {
                        annotations: parsed.annotations.clone(),
                        overlay_text: parsed.overlay_text.clone(),
                        mode: mode_now,
                        active: true,
                    },
                );
            } else {
                let _ = app.emit("overlay:clear", ());
            }

            {
                let mut hist = self.history.lock().await;
                hist.push(ConversationTurn {
                    role: "assistant".to_string(),
                    content: serde_json::to_string(&parsed).unwrap_or_else(|_| raw_text.clone()),
                });
            }

            let safety = evaluate_turn(
                &parsed,
                &ui_tree.elements,
                &ui_tree.window_title,
                current_settings.confirm_sensitive_actions,
                (reviewing_alternative || matches!(route, "decider" | "learned"))
                    && mode_now == AgentMode::Autonomous,
            );
            if safety.blocked {
                self.set_status(
                    &app,
                    AgentStatus::AwaitingConfirmation,
                    step,
                    if is_tr {
                        "Onay bekleniyor..."
                    } else {
                        "Awaiting approval..."
                    },
                );
                let (conf_id, rx) = self
                    .coordinator
                    .register_confirmation(run_id, ui_tree.window_title.clone())
                    .await;

                // A pointer click on Approve must not activate the command bar.
                if let Some(pill) = app.get_webview_window("command-bar") {
                    platform_win::set_window_no_activate(&pill, true);
                }

                let delivered = app.emit_to(
                    "command-bar",
                    "agent:confirmation-required",
                    ConfirmationRequestEvent {
                        id: conf_id,
                        run_id,
                        window_title: ui_tree.window_title.clone(),
                        reasons: approval_summary(&safety, is_tr),
                        matched_keywords: vec![],
                        actions: vec![],
                        overlay_text: String::new(),
                        target_control: match parsed.actions.as_slice() {
                            [AgentAction::ClickElement { id, .. }] => ui_tree
                                .elements
                                .iter()
                                .find(|e| e.id == *id)
                                .map(|e| crate::ui_tree::redact_sensitive_text(&e.name)),
                            _ => None,
                        },
                    },
                );

                let approved = if delivered.is_err() {
                    None
                } else {
                    tokio::select! {
                        _ = step_token.cancelled() => None,
                        _ = tokio::time::sleep(Duration::from_secs(60)) => None,
                        res = rx => res.ok(),
                    }
                };
                // Remove only the outstanding request, never a newer prompt.
                if approved.is_none() {
                    self.coordinator.resolve_confirmation(conf_id, false).await;
                }
                let _ = app.emit_to("command-bar", "agent:confirmation-cleared", ());

                if self.coordinator.is_aborted() || self.coordinator.current_run_id() != run_id {
                    break;
                }
                if self.coordinator.has_pending_steering() {
                    continue;
                }
                let Some(approved) = approved else {
                    if step_token.is_cancelled() {
                        continue;
                    }
                    self.emit_error(
                        &app,
                        step,
                        if is_tr {
                            "Onay alınamadı veya süresi doldu. İşlem yapılmadı."
                        } else {
                            "Approval expired or was unavailable. No action was sent."
                        },
                    );
                    break;
                };
                if !approved {
                    if route == "learned" {
                        self.choices.lock().unwrap().forget(&active_goal, &ui_tree);
                    }
                    complete = true;
                    break;
                }
                self.set_status(
                    &app,
                    AgentStatus::Executing,
                    step,
                    if is_tr {
                        "Devam ediyorum…"
                    } else {
                        "Resuming…"
                    },
                );
            }

            // Bind approvals and desktop input to the original external window.
            // Compare native titles on Windows, not two potentially incomplete
            // UIA tree reads. A changed title requires a completely new plan.
            if mode_now == AgentMode::Autonomous
                && (safety.blocked || Interaction::from_batch(&parsed.actions).is_some())
            {
                let mut state = platform_win::input_target(
                    original_window,
                    app.get_webview_window("command-bar").as_ref(),
                    &step_token,
                )
                .await;
                if !cfg!(target_os = "windows") && safety.blocked {
                    if original_hwnd.is_some()
                        && platform_win::last_external_hwnd() != original_hwnd
                    {
                        state = platform_win::Focus::Changed;
                    } else if !ui_tree.window_title.is_empty() {
                        let b = frame.monitor;
                        let live =
                            tokio::task::spawn_blocking(move || read_active_ui_tree(&b)).await;
                        if !live.is_ok_and(|t| {
                            t.window_title == ui_tree.window_title && t.app_id == ui_tree.app_id
                        }) {
                            state = platform_win::Focus::Retitled;
                        }
                    }
                }
                if step_token.is_cancelled() {
                    continue;
                }
                if state == platform_win::Focus::Retitled
                    && !refreshed_window
                    && route == "planner"
                    && step < max_steps
                    && !reviewing_alternative
                    && photo_request.is_none()
                {
                    refreshed_window = true;
                    last_action_sig.clear();
                    self.dedup.lock().unwrap().invalidate();
                    pending_tool_outputs.push("Window title changed before dispatch. No input was sent. Approval no longer applies. Inspect the current page and verify the goal before proposing a fresh plan.".into());
                    self.record(format!("#{run_id}.{step} · refreshed window"));
                    continue;
                }
                if state != platform_win::Focus::Ready {
                    self.emit_error(
                        &app,
                        step,
                        if is_tr {
                            "Hedef pencere değişti. Yanlış yere işlem yapmamak için durdum."
                        } else {
                            "The target changed. I stopped before sending input to another window."
                        },
                    );
                    break;
                }
            }

            // Refresh once, without dispatching the stale action or carrying approval forward.
            let can_refresh = route == "planner"
                && photo_request.is_none()
                && !safety.blocked
                && !refreshed_target
                && step < max_steps;
            // A slow response may refer to a previous feed position.
            if let Some(
                AgentAction::Click { x, y, .. }
                | AgentAction::DoubleClick { x, y, .. }
                | AgentAction::RightClick { x, y, .. },
            ) = parsed.actions.first()
            {
                if safety.blocked
                    || photo_request.is_some()
                    || llm_start.elapsed() >= Duration::from_secs(2)
                {
                    let (x, y, reference) = (*x, *y, probe.clone());
                    let stable = tokio::task::spawn_blocking(move || {
                        reference.still_matches(chosen_idx, x, y)
                    })
                    .await
                    .unwrap_or(false);
                    if step_token.is_cancelled() {
                        continue;
                    }
                    if !stable {
                        if can_refresh {
                            refreshed_target = true;
                            pending_tool_outputs.push("The click target moved. No input sent. Re-identify the intended target on the new screen before acting.".into());
                            continue;
                        }
                        self.emit_error(
                            &app,
                            step,
                            if is_tr {
                                "Ekrandaki hedef değişti. Tıklamadım."
                            } else {
                                "The target changed. No click was sent."
                            },
                        );
                        break;
                    }
                }
            }
            // Input must still refer to the exact same control after any wait for approval.
            if let [AgentAction::ClickElement { id, .. }] = parsed.actions.as_slice() {
                let bounds = frame.monitor;
                let latest =
                    tokio::task::spawn_blocking(move || read_active_ui_tree(&bounds)).await;
                if step_token.is_cancelled() {
                    continue;
                }
                let id = *id;
                let stable = latest.as_ref().is_ok_and(|live| {
                    crate::decide::unchanged(&ui_tree, live, id)
                        && (route != "photo"
                            || photo_request.is_some_and(|r| {
                                r.select(live) == crate::photo::Selection::One(id)
                            }))
                });
                let mut relocated = false;
                if !stable
                    && !safety.blocked
                    && photo_request.is_none()
                    && matches!(route, "local" | "planner")
                    && matches!(
                        parsed.actions[0],
                        AgentAction::ClickElement {
                            button: None,
                            double: false,
                            ..
                        }
                    )
                    && original_hwnd.is_some()
                    && original_hwnd == platform_win::last_external_hwnd()
                {
                    if let Ok(fresh) = latest {
                        if let Some(new_id) = recovery::relocate(&ui_tree, &fresh, id) {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            let live =
                                tokio::task::spawn_blocking(move || read_active_ui_tree(&bounds))
                                    .await;
                            if step_token.is_cancelled() {
                                continue;
                            }
                            if live.is_ok_and(|t| {
                                crate::decide::unchanged(&fresh, &t, new_id)
                                    && recovery::relocate(&ui_tree, &t, id) == Some(new_id)
                            }) && original_hwnd == platform_win::last_external_hwnd()
                            {
                                parsed.actions[0] = AgentAction::ClickElement {
                                    id: new_id,
                                    button: None,
                                    double: false,
                                };
                                if !evaluate_turn(
                                    &parsed,
                                    &fresh.elements,
                                    &fresh.window_title,
                                    current_settings.confirm_sensitive_actions,
                                    false,
                                )
                                .blocked
                                {
                                    ui_tree = fresh;
                                    relocated = true;
                                    self.record(format!("#{run_id}.{step} · relocated"));
                                }
                            }
                        }
                    }
                }
                if !stable && !relocated {
                    if can_refresh {
                        refreshed_target = true;
                        pending_tool_outputs.push("The target changed before the click. No input was sent. Locate it again in the latest screenshot.".into());
                        continue;
                    }
                    self.emit_error(
                        &app,
                        step,
                        if is_tr {
                            "Hedef değişti. Tıklama iptal edildi."
                        } else {
                            "The control changed. Click cancelled."
                        },
                    );
                    break;
                }
            }
            if page_used.is_some() {
                let bounds = frame.monitor;
                let live = tokio::task::spawn_blocking(move || read_active_ui_tree(&bounds)).await;
                if step_token.is_cancelled() {
                    continue;
                }
                if original_hwnd != platform_win::last_external_hwnd()
                    || !live.is_ok_and(|t| recovery::same_document(&ui_tree, &t))
                {
                    self.emit_error(
                        &app,
                        step,
                        if is_tr {
                            "Belge odağı değişti. Kaydırmayı durdurdum."
                        } else {
                            "Document focus changed. Stopped scrolling."
                        },
                    );
                    break;
                }
            }
            // 4. Execute ordered OS actions (chunking GUI segments & inline Computer-Use tools)
            let os_actions: Vec<AgentAction> = parsed
                .actions
                .iter()
                .filter(|a| a.is_os_input())
                .cloned()
                .collect();
            let had_os_actions = !os_actions.is_empty();
            let mut exec_ms = 0u64;
            let mut produced_tool_output = false;
            let mut step_had_gui = false;

            if !parsed.done && !parsed.overlay_text.trim().is_empty() {
                let _ = app.emit_to(
                    "command-bar",
                    "agent:reply",
                    AgentReplyEvent {
                        text: parsed.overlay_text.clone(),
                        speak: false,
                        timestamp_ms: now_ms(),
                    },
                );
            }

            if had_os_actions
                && self.settings.read().await.mode == AgentMode::Autonomous
                && self.coordinator.is_autonomous.load(Ordering::SeqCst)
            {
                let step_label = if !parsed.overlay_text.trim().is_empty() {
                    parsed.overlay_text.clone()
                } else if is_tr {
                    "Uygulanıyor...".to_string()
                } else {
                    "Executing...".to_string()
                };
                self.set_status(&app, AgentStatus::Executing, step, step_label);

                let exec_start = Instant::now();
                let mut drawn_clock = None;
                let mut resolved_actions = Vec::with_capacity(os_actions.len());
                for act in os_actions {
                    match act {
                        requested @ AgentAction::DrawClock { .. } => {
                            if clock_drawn {
                                complete = true;
                                break 'steps;
                            }
                            let Some(win) = paint else {
                                self.emit_error(&app,step,if is_tr{"Paint penceresini öne alın ve boş tuvalde kalemi seçin."}else{"Bring Paint to the front and select the pencil on a blank canvas."});
                                break 'steps;
                            };
                            let (hwnd, pid, bounds) = (win.hwnd, win.process_id, frame.monitor);
                            if platform_win::input_target(
                                Some(win),
                                app.get_webview_window("command-bar").as_ref(),
                                &step_token,
                            )
                            .await
                                != platform_win::Focus::Ready
                            {
                                self.emit_error(
                                    &app,
                                    step,
                                    if is_tr {
                                        "Etkin pencere değişti. Çizim durduruldu."
                                    } else {
                                        "The active window changed. Drawing stopped."
                                    },
                                );
                                break 'steps;
                            }
                            let mut prepared = None;
                            // Store apps may publish their HWND before the first canvas frame.
                            for attempt in 0..4 {
                                if attempt > 0 {
                                    tokio::time::sleep(Duration::from_millis(160)).await;
                                }
                                if step_token.is_cancelled() {
                                    continue 'steps;
                                }
                                let action = requested.clone();
                                prepared = tokio::task::spawn_blocking(move || {
                                    crate::clock::prepare(hwnd, pid, chosen_idx, bounds, action)
                                })
                                .await
                                .ok()
                                .flatten();
                                if prepared.is_some() {
                                    break;
                                }
                            }
                            if step_token.is_cancelled() {
                                continue 'steps;
                            }
                            let Some(strokes) = prepared else {
                                self.emit_error(&app,step,if is_tr{"Paint’te yeterli boş beyaz alan bulunamadı. Pencereyi büyütün ve kalemi seçin."}else{"No usable blank white area in Paint. Enlarge the canvas and select the pencil."});
                                break 'steps;
                            };
                            drawn_clock = Some((hwnd, pid, bounds, strokes.clone()));
                            resolved_actions.extend(strokes);
                            clock_drawn = true;
                            parsed.done = false;
                        }
                        AgentAction::ClickElement { id, button, double } => {
                            match resolve_click_element(id, button, double, &ui_tree.elements) {
                                Ok(resolved) => resolved_actions.push(resolved),
                                Err(err_msg) => {
                                    pending_tool_outputs.push(err_msg);
                                    continue 'steps;
                                }
                            }
                        }
                        other => resolved_actions.push(other),
                    }
                }

                let mut current_bounds: MonitorBounds = frame.monitor;
                let mut batch_buf: Vec<AgentAction> = Vec::new();
                let mut aborted_or_steered = false;
                let mut user_took_over = false;

                for next in resolved_actions
                    .into_iter()
                    .map(Some)
                    .chain(std::iter::once(None))
                {
                    if step_token.is_cancelled() {
                        continue 'steps;
                    }
                    let act = next.unwrap_or(AgentAction::Wait { ms: 0 });
                    let is_high_level = matches!(
                        act,
                        AgentAction::Wait { ms: 0 }
                            | AgentAction::OpenUrl { .. }
                            | AgentAction::LaunchApp { .. }
                            | AgentAction::SwitchMonitor { .. }
                            | AgentAction::FocusWindow { .. }
                            | AgentAction::ManageWindow { .. }
                            | AgentAction::RunShell { .. }
                            | AgentAction::SystemQuery { .. }
                            | AgentAction::SystemControl { .. }
                            | AgentAction::ClipboardRead
                            | AgentAction::ClipboardWrite { .. }
                    );

                    if is_high_level {
                        if !batch_buf.is_empty() {
                            let seg = std::mem::take(&mut batch_buf);
                            let seg_has_gui = seg.iter().any(|a| {
                                matches!(
                                    a,
                                    AgentAction::Move { .. }
                                        | AgentAction::Click { .. }
                                        | AgentAction::DoubleClick { .. }
                                        | AgentAction::RightClick { .. }
                                        | AgentAction::DragDrop { .. }
                                        | AgentAction::DragPath { .. }
                                        | AgentAction::TypeText { .. }
                                        | AgentAction::Hotkey { .. }
                                        | AgentAction::Scroll { .. }
                                )
                            });
                            if seg_has_gui {
                                step_had_gui = true;
                                // Check again after slow target lookup. Never send a
                                // partial batch twice, or steal focus after a switch.
                                let state = platform_win::input_target(
                                    original_window,
                                    app.get_webview_window("command-bar").as_ref(),
                                    &step_token,
                                )
                                .await;
                                if step_token.is_cancelled() {
                                    continue 'steps;
                                }
                                if state != platform_win::Focus::Ready {
                                    self.emit_error(
                                        &app,
                                        step,
                                        if is_tr {
                                            "Etkin pencere değişti. Girdi göndermedim."
                                        } else {
                                            "The active window changed. Input was not sent."
                                        },
                                    );
                                    break 'steps;
                                }
                            }
                            let speed = self.settings.read().await.mouse_speed;
                            let clock_target =
                                drawn_clock.as_ref().map(|(hwnd, pid, _, _)| (*hwnd, *pid));
                            let cancel_flag = Arc::clone(&step_ctrl.batch_cancel);
                            let auto_flag = Arc::clone(&self.coordinator.is_autonomous);
                            let b_copy = current_bounds;
                            let app_for_batch = app.clone();
                            let settings_arc = Arc::clone(&self.settings);
                            let settings_path = self.settings_path.clone();

                            let batch_res = tokio::task::spawn_blocking(move || {
                                let mut driver = EnigoInputDriver::new(original_hwnd)?;
                                if let Some((hwnd, pid)) = clock_target {
                                    return crate::clock::draw(
                                        &seg,
                                        &b_copy,
                                        &cancel_flag,
                                        &auto_flag,
                                        &mut driver,
                                        |arc| {
                                            crate::clock::verify(hwnd, pid, chosen_idx, b_copy, arc)
                                        },
                                        is_tr,
                                    );
                                }
                                let outcome = execute_batch(
                                    &seg,
                                    &b_copy,
                                    speed,
                                    &cancel_flag,
                                    &auto_flag,
                                    None,
                                    &mut driver,
                                    &mut |ev| match ev {
                                        BatchEvent::CursorMoved { .. }
                                        | BatchEvent::Clicked { .. } => {}
                                        BatchEvent::OverlayStyleChanged { style } => {
                                            if let Ok(mut s) = settings_arc.try_write() {
                                                s.overlay_style.merge(&style);
                                                let _ = save_settings(&settings_path, &s);
                                                let _ = app_for_batch.emit_to(
                                                    "overlay",
                                                    "overlay:style-updated",
                                                    s.overlay_style.clone(),
                                                );
                                            }
                                        }
                                        BatchEvent::ActionCompleted { .. } => {}
                                    },
                                )?;
                                Ok::<BatchOutcome, String>(outcome)
                            })
                            .await;

                            match batch_res {
                                Ok(Ok(BatchOutcome::Cancelled { .. })) => {
                                    aborted_or_steered = true;
                                    break;
                                }
                                Ok(Ok(BatchOutcome::UserTakeover { .. })) => {
                                    user_took_over = true;
                                    aborted_or_steered = true;
                                    break;
                                }
                                Ok(Err(err)) => {
                                    self.emit_error(&app, step, format!("Girdi hatası: {err}"));
                                    aborted_or_steered = true;
                                    break;
                                }
                                Err(join_err) => {
                                    self.emit_error(&app, step, join_err.to_string());
                                    aborted_or_steered = true;
                                    break;
                                }
                                Ok(Ok(BatchOutcome::Completed { .. })) => {}
                            }
                        }

                        if step_token.is_cancelled()
                            || self.coordinator.is_aborted()
                            || self.coordinator.current_run_id() != run_id
                        {
                            aborted_or_steered = true;
                            break;
                        }

                        match act {
                            AgentAction::OpenUrl { .. } | AgentAction::LaunchApp { .. } => {
                                let result = match Target::from_action(&act) {
                                    Ok(Some(mut target)) => {
                                        target.bind(self.ws_bridge.current_page().await);
                                        self.launches
                                            .lock()
                                            .await
                                            .ensure(
                                                run_id,
                                                target,
                                                &step_token,
                                                current_settings.learning_enabled,
                                            )
                                            .await
                                    }
                                    _ => Err("Invalid launch target".into()),
                                };
                                if step_token.is_cancelled() {
                                    continue 'steps;
                                }
                                let msg = match result {
                                    Ok(Outcome::Ready(index)) => {
                                        active_monitor_idx = index;
                                        "Target window found. Continue there. Do not reopen."
                                    }
                                    Ok(Outcome::Requested) => {
                                        "Launch dispatched. Verify target first."
                                    }
                                    Ok(Outcome::Duplicate) => "Duplicate blocked. Reuse or stop.",
                                    Err(err) => {
                                        self.emit_error(&app, step, err);
                                        break 'steps;
                                    }
                                };
                                produced_tool_output = true;
                                pending_tool_outputs.push(msg.to_string());
                            }
                            AgentAction::SwitchMonitor { monitor } => {
                                if let Some(mi) = monitors.get(monitor) {
                                    active_monitor_idx = Some(monitor);
                                    current_bounds = mi.bounds;
                                    last_bounds = Some(current_bounds);
                                    align_overlay_to_bounds(&app, &current_bounds);
                                    pending_tool_outputs.push(format!(
                                        "Switched capture target to Monitor #{monitor} ({}x{}).",
                                        mi.bounds.width, mi.bounds.height
                                    ));
                                } else {
                                    pending_tool_outputs.push(format!(
                                        "switch_monitor failed: Monitor #{monitor} out of range ({} monitors connected).",
                                        monitors.len()
                                    ));
                                }
                            }
                            AgentAction::FocusWindow { title } => {
                                let mons_clone = monitors.clone();
                                let q = title.clone();
                                match tokio::task::spawn_blocking(move || {
                                    platform_win::focus_window_by_title(&q, &mons_clone)
                                })
                                .await
                                {
                                    Ok(Ok(win)) => {
                                        if let Some(m_idx) = win.monitor_index {
                                            active_monitor_idx = Some(m_idx);
                                            if let Some(mi) = monitors.get(m_idx) {
                                                current_bounds = mi.bounds;
                                                last_bounds = Some(current_bounds);
                                                align_overlay_to_bounds(&app, &current_bounds);
                                            }
                                        }
                                        pending_tool_outputs.push(format!(
                                            "Focused window \"{}\" on Monitor {:?}.",
                                            win.title, win.monitor_index
                                        ));
                                    }
                                    Ok(Err(e)) => pending_tool_outputs
                                        .push(format!("focus_window failed: {e}")),
                                    Err(e) => pending_tool_outputs
                                        .push(format!("focus_window task error: {e}")),
                                }
                            }
                            AgentAction::ManageWindow { title, op, monitor } => {
                                let mons_clone = monitors.clone();
                                match tokio::task::spawn_blocking(move || {
                                    platform_win::manage_window(
                                        title.as_deref(),
                                        &op,
                                        monitor,
                                        &mons_clone,
                                    )
                                })
                                .await
                                {
                                    Ok(Ok((msg, opt_mon))) => {
                                        if let Some(m_idx) = opt_mon {
                                            active_monitor_idx = Some(m_idx);
                                            if let Some(mi) = monitors.get(m_idx) {
                                                current_bounds = mi.bounds;
                                                last_bounds = Some(current_bounds);
                                                align_overlay_to_bounds(&app, &current_bounds);
                                            }
                                        }
                                        pending_tool_outputs.push(msg);
                                    }
                                    Ok(Err(e)) => pending_tool_outputs
                                        .push(format!("manage_window failed: {e}")),
                                    Err(e) => pending_tool_outputs
                                        .push(format!("manage_window task error: {e}")),
                                }
                            }
                            AgentAction::RunShell {
                                command,
                                timeout_ms,
                            } => {
                                let shell_msg = if is_tr {
                                    "Sistem komutu çalıştırılıyor..."
                                } else {
                                    "Running command..."
                                };
                                self.set_status(&app, AgentStatus::Executing, step, shell_msg);
                                match system_tools::run_shell_command(
                                    &command,
                                    timeout_ms,
                                    &step_token,
                                )
                                .await
                                {
                                    Ok(out) => pending_tool_outputs
                                        .push(format!("[run_shell `{command}` output]:\n{out}")),
                                    Err(e) => pending_tool_outputs
                                        .push(format!("[run_shell `{command}` error]: {e}")),
                                }
                                produced_tool_output = true;
                            }
                            AgentAction::SystemQuery { kind, arg } => {
                                let q_msg = if is_tr {
                                    "Sistem bilgisi sorgulanıyor..."
                                } else {
                                    "Querying system..."
                                };
                                self.set_status(&app, AgentStatus::Executing, step, q_msg);
                                match system_tools::run_system_query(
                                    &kind,
                                    arg.as_deref(),
                                    &step_token,
                                )
                                .await
                                {
                                    Ok(out) => pending_tool_outputs
                                        .push(format!("[system_query `{kind}` output]:\n{out}")),
                                    Err(e) => pending_tool_outputs
                                        .push(format!("[system_query `{kind}` error]: {e}")),
                                }
                                produced_tool_output = true;
                            }
                            AgentAction::SystemControl { command, value } => {
                                match system_tools::run_system_control(&command, value, &step_token)
                                    .await
                                {
                                    Ok(out) => pending_tool_outputs
                                        .push(format!("[system_control `{command}`]: {out}")),
                                    Err(e) => pending_tool_outputs
                                        .push(format!("[system_control `{command}` error]: {e}")),
                                }
                            }
                            AgentAction::ClipboardRead => {
                                match tokio::task::spawn_blocking(system_tools::clipboard_read_sync)
                                    .await
                                {
                                    Ok(Ok(clip)) => pending_tool_outputs
                                        .push(format!("[clipboard_read]:\n{clip}")),
                                    Ok(Err(e)) => pending_tool_outputs
                                        .push(format!("[clipboard_read error]: {e}")),
                                    Err(e) => pending_tool_outputs
                                        .push(format!("[clipboard_read task error]: {e}")),
                                }
                                produced_tool_output = true;
                            }
                            AgentAction::ClipboardWrite { text } => {
                                match tokio::task::spawn_blocking(move || {
                                    system_tools::clipboard_write_sync(&text)
                                })
                                .await
                                {
                                    Ok(Ok(())) => {
                                        pending_tool_outputs.push("Clipboard updated.".to_string())
                                    }
                                    Ok(Err(e)) => pending_tool_outputs
                                        .push(format!("[clipboard_write error]: {e}")),
                                    Err(e) => pending_tool_outputs
                                        .push(format!("[clipboard_write task error]: {e}")),
                                }
                            }
                            _ => {}
                        }
                    } else {
                        batch_buf.push(act);
                    }
                }

                if !aborted_or_steered && !step_token.is_cancelled() {
                    if let Some((hwnd, pid, bounds, strokes)) = drawn_clock {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        let visible = tokio::task::spawn_blocking(move || {
                            crate::clock::verify(hwnd, pid, chosen_idx, bounds, &strokes)
                        })
                        .await
                        .unwrap_or(false);
                        if step_token.is_cancelled() {
                            continue 'steps;
                        }
                        if !visible {
                            self.emit_error(&app,step,if is_tr{"Çizimi doğrulayamadım. Paint’te beyaz tuval ve koyu renkli kalem veya fırça seçin."}else{"Could not verify the drawing. Select a dark pencil or brush on a white Paint canvas."});
                            break 'steps;
                        }
                    }
                }
                exec_ms = exec_start.elapsed().as_millis() as u64;

                if aborted_or_steered {
                    if user_took_over {
                        complete = true;
                        let _ = app.emit_to(
                            "command-bar",
                            "agent:reply",
                            AgentReplyEvent {
                                text: if is_tr {
                                    "Kontrol sizde. Devam etmek için konuşabilirsiniz.".to_string()
                                } else {
                                    "You're in control. Speak anytime to continue.".to_string()
                                },
                                speak: false,
                                timestamp_ms: now_ms(),
                            },
                        );
                        break;
                    }
                    if self.coordinator.is_aborted() || self.coordinator.current_run_id() != run_id
                    {
                        break;
                    }
                    if self.coordinator.has_pending_steering() {
                        continue;
                    }
                    if self.snapshot().status == AgentStatus::Error {
                        break;
                    }
                }
            }

            let mut reaction = None;
            let feedback_start = Instant::now();
            if step_had_gui && !step_token.is_cancelled() {
                if let Some(kind) = Interaction::from_batch(&parsed.actions) {
                    let kind = page_used.map(Page::kind).unwrap_or(kind);
                    let scope = if current_settings.learning_enabled {
                        self.choices.lock().unwrap().scope(&ui_tree)
                    } else {
                        None
                    };
                    let budget = if current_settings.learning_enabled {
                        self.launches
                            .lock()
                            .await
                            .response_budget(kind, scope.as_deref())
                    } else {
                        240
                    };
                    let token = step_token.clone();
                    // Capture locally without exposing the floating status card as evidence.
                    let hidden = temporarily_hidden
                        .then(|| app.get_webview_window("command-bar"))
                        .flatten();
                    if let Some(pill) = &hidden {
                        let _ = pill.hide();
                    }
                    let point = recovery::click_point(&parsed.actions, &ui_tree);
                    let grace = point.is_some() || wheel.is_some();
                    let reference = probe.clone();
                    let effect = tokio::task::spawn_blocking(move || {
                        reference.observe(chosen_idx, budget, &token, point, grace)
                    })
                    .await
                    .unwrap_or(Effect::Unknown);
                    if let Some(pill) = hidden {
                        platform_win::set_window_no_activate(&pill, true);
                        let _ = pill.show();
                    }
                    if step_token.is_cancelled() {
                        continue;
                    }
                    reaction = Some(effect);
                    last_effect = Some(effect);
                    if route == "planner" {
                        recovery.observe(&ui_tree, &parsed.actions, effect, safety.blocked);
                        if designing {
                            design.observe(&ui_tree, &parsed.actions, effect);
                            self.dedup.lock().unwrap().invalidate();
                        }
                    }
                    if current_settings.learning_enabled
                        && self.settings.read().await.learning_enabled
                    {
                        self.launches
                            .lock()
                            .await
                            .observe_response(kind, effect, scope.as_deref());
                        if step == 1
                            && photo_request.is_none()
                            && current_settings.custom_instructions.trim().is_empty()
                            && ((matches!(route, "decider" | "learned")
                                && safety.matched_keywords == ["uncertain_target"])
                                || (route == "planner" && !safety.blocked && click_only))
                        {
                            let mut hints = self.choices.lock().unwrap();
                            if let ([AgentAction::ClickElement { id, .. }], Effect::Changed(_)) =
                                (parsed.actions.as_slice(), effect)
                            {
                                hints.remember(&active_goal, &ui_tree, *id, route == "learned");
                            } else {
                                hints.forget(&active_goal, &ui_tree);
                            }
                        }
                    }
                }
            }
            if reaction.is_some() {
                exec_ms += feedback_start.elapsed().as_millis() as u64;
            }
            last_step_had_gui = step_had_gui;

            let payload_kb = frame.payload_bytes / 1024;
            tracing::info!(
                "Step {step} timings: capture_ms={} uia_ms={} llm_ms={} exec_ms={} payload_kb={} ui_elements={}",
                frame.capture_ms,
                ui_tree.capture_ms,
                llm_ms,
                exec_ms,
                payload_kb,
                ui_tree.elements.len()
            );

            let kinds = parsed
                .actions
                .iter()
                .map(AgentAction::action_type_name)
                .collect::<Vec<_>>()
                .join(", ");
            self.record(format!(
                "#{run_id}.{step} {route} · {kinds} · {} / {} / {llm_ms} / {exec_ms} ms",
                frame.capture_ms, ui_tree.capture_ms
            ));
            let _ = app.emit_to(
                "command-bar",
                "agent:telemetry",
                TelemetryEvent {
                    capture_ms: frame.capture_ms,
                    ui_tree_ms: ui_tree.capture_ms,
                    llm_ms,
                    exec_ms,
                    payload_kb,
                    ui_elements: ui_tree.elements.len(),
                    frame_changed: frame.changed,
                    window_title: ui_tree.window_title.clone(),
                },
            );

            if step_token.is_cancelled() {
                continue;
            }
            produced_tool_output |= !pending_tool_outputs.is_empty();
            let latest_mode = self.settings.read().await.mode;
            if (route != "planner" || photo_request.is_some())
                && step_had_gui
                && !self.coordinator.has_pending_steering()
            {
                if let (Some(page), Some(Effect::Quiet), Some(hwnd)) =
                    (wheel, reaction, original_hwnd)
                {
                    if route == "local"
                        && !safety.blocked
                        && step < max_steps
                        && latest_mode == AgentMode::Autonomous
                    {
                        page_retry = Some((page, ui_tree, probe, hwnd));
                        continue;
                    }
                }
                if matches!(reaction, Some(Effect::Quiet | Effect::Unknown)) {
                    self.emit_error(
                        &app,
                        step,
                        if is_tr {
                            "Ekrandaki değişikliği doğrulayamadım. İşlemi tekrarlamadım."
                        } else {
                            "Could not verify a visible response. I did not repeat the action."
                        },
                    );
                    break;
                }
                complete = true;
                break;
            }
            let is_final_turn = !step_had_gui
                && !produced_tool_output
                && (parsed.done
                    || latest_mode == AgentMode::Guide
                    || (style_changed && !had_os_actions && parsed.annotations.is_empty()));

            if is_final_turn {
                if !parsed.overlay_text.trim().is_empty() {
                    let _ = app.emit_to(
                        "command-bar",
                        "agent:reply",
                        AgentReplyEvent {
                            text: parsed.overlay_text.clone(),
                            speak: true,
                            timestamp_ms: now_ms(),
                        },
                    );
                }
                if !self.coordinator.has_pending_steering() {
                    complete = true;
                    break;
                }
            }

            if step_had_gui && reaction.is_none() {
                tokio::select! {
                    _ = step_token.cancelled() => {
                        if self.coordinator.is_aborted() || self.coordinator.current_run_id() != run_id {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_millis(45)) => {}
                }
            }
        }

        let _guard = self.submissions.lock().await;
        if self.coordinator.current_run_id() != run_id {
            return;
        }
        if !complete && self.snapshot().status != AgentStatus::Error {
            self.emit_error(&app, max_steps, "Görev tamamlanamadı / Task incomplete");
        }
        let _ = app.global_shortcut().unregister("Escape");
        let _ = app.emit_to("command-bar", "agent:confirmation-cleared", ());
        if let Some(pill) = app.get_webview_window("command-bar") {
            platform_win::set_window_no_activate(&pill, false);
        }
        self.coordinator.finish_run(run_id);

        if self.snapshot().status != AgentStatus::Error {
            self.set_status(&app, AgentStatus::Idle, 0, "");
        }
    }
}

pub fn align_overlay_to_bounds(app: &AppHandle, bounds: &MonitorBounds) {
    if let Some(overlay) = app.get_webview_window("overlay") {
        let _ = overlay.set_position(PhysicalPosition::new(bounds.origin_x, bounds.origin_y));
        let _ = overlay.set_size(PhysicalSize::new(bounds.width, bounds.height));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paint_search_is_replaced_only_for_paint_tasks() {
        let mut plan=crate::schema::parse_agent_response(r#"{"requires_confirmation":true,"actions":[{"type":"click","x":385,"y":985,"button":null,"label":null},{"type":"type_text","text":"paint","submit":true}]}"#).unwrap();
        prepare_turn(&mut plan, "Send paint in Mail", false);
        assert_eq!(plan.actions.len(), 2);
        assert!(evaluate_turn(&plan, &[], "Mail", true, false).blocked);
        prepare_turn(&mut plan, "Paint aç ve saat çiz", false);
        assert!(matches!(plan.actions.as_slice(),[AgentAction::LaunchApp{app}] if app=="paint"));
        assert!(!evaluate_turn(&plan, &[], "Start", true, false).blocked);
    }

    #[test]
    fn draw_after_launch_wait_or_toolbar_click() {
        let mut plan=crate::schema::parse_agent_response(r#"{"actions":[{"type":"launch_app","app":"paint"},{"type":"wait","ms":500},{"type":"draw_clock","x":500,"y":500,"radius":150,"hour":10,"minute":10}]}"#).unwrap();
        let mut cold = plan.clone();
        prepare_turn(&mut cold, "paint aç", false);
        assert!(matches!(
            cold.actions.as_slice(),
            [AgentAction::LaunchApp { .. }]
        ));
        prepare_turn(&mut plan, "paint aç", true);
        assert!(matches!(
            plan.actions.as_slice(),
            [AgentAction::DrawClock { .. }]
        ));
        assert!(!evaluate_turn(&plan, &[], "Adsız — Paint", true, false).blocked);
        plan.actions.insert(
            0,
            AgentAction::Click {
                x: 50,
                y: 80,
                button: None,
                label: None,
            },
        );
        prepare_turn(&mut plan, "paint aç", true);
        assert!(matches!(
            plan.actions.as_slice(),
            [AgentAction::Click { .. }]
        ));
    }

    #[test]
    fn local_count_only_for_explicit_requests() {
        assert!(installed_count_request(
            "Bilgisayarımda kaç tane program var?"
        ));
        assert!(!installed_count_request(
            "kaç program yüklü ve hepsini kaldır"
        ));
    }

    #[test]
    fn opening_clause_keeps_the_user_goal_for_the_first_observation() {
        for text in [
            "Paint aç ve rakamlı saat çiz",
            "YouTube aç, son videomu incele",
            "Open Paint and draw a clock",
        ] {
            assert!(opening_clause(text).is_some());
            assert!(direct_action(text).is_none());
        }
        for text in [
            "YouTube ve Gmail aç",
            "Paint açma, nedenini açıkla",
            "Paint aç ve çiz?",
            "open example.org and buy",
            "Paint aç",
        ] {
            assert!(opening_clause(text).is_none());
        }
        assert!(direct_action("Youtube aç.").is_some());
    }
    #[test]
    fn only_explicit_single_target_requests_use_shortcuts() {
        for p in ["YouTube açma", "do not open Chrome", "don't launch Paint"] {
            assert!(declines_launch(p));
        }
        assert!(!declines_launch("YouTube aç"));
        for p in [
            "YouTube açma",
            "Chrome açma",
            "do not open Chrome",
            "YouTube ve Gmail aç",
            "youtube aç ve son videomu analiz et",
            "github",
            "Paint aç saat çiz",
        ] {
            assert!(direct_action(p).is_none(), "{p}");
        }
        assert!(matches!(
            direct_action("Google Chrome aç"),
            Some((AgentAction::LaunchApp { .. }, _))
        ));
        assert!(direct_action("VS Code aç").is_some());
        assert_eq!(
            detect_direct_open_url("open https://example.org/CaseSensitive")
                .unwrap()
                .0,
            "https://example.org/CaseSensitive"
        );
    }
    #[test]
    fn test_detect_direct_open_url_fast_path() {
        assert_eq!(
            detect_direct_open_url("Chrome aç YouTube'a gir"),
            Some(("https://www.youtube.com".to_string(), "YouTube".to_string()))
        );
        assert_eq!(
            detect_direct_open_url("youtube aç"),
            Some(("https://www.youtube.com".to_string(), "YouTube".to_string()))
        );
        assert_eq!(
            detect_direct_open_url("github.com aç"),
            Some(("https://github.com/".to_string(), "github.com".to_string()))
        );
        assert_eq!(
            detect_direct_open_url("open https://openai.com"),
            Some(("https://openai.com/".to_string(), "openai.com".to_string()))
        );
        // Analytical, query, multi-step, or risky commands must NOT use fast-path
        assert!(detect_direct_open_url("youtube aç ve lofi music ara").is_none());
        assert!(detect_direct_open_url("youtube istatistik göster").is_none());
        assert!(detect_direct_open_url("dosyayı sil").is_none());
    }

    #[test]
    fn test_detect_direct_launch_app_fast_path() {
        for (prompt, expected) in [
            ("CapCut’ı aç", "capcut"),
            ("Cap Cut aç", "capcut"),
            ("Canva’yı aç", "canva"),
            ("open Canva", "canva"),
        ] {
            assert!(
                matches!(direct_action(prompt),Some((AgentAction::LaunchApp{app},_)) if app == expected)
            );
        }
        assert!(matches!(
            direct_action("canva.com aç"),
            Some((AgentAction::OpenUrl { .. }, _))
        ));
        assert!(direct_action("canva açma").is_none());
        assert!(direct_action("CapCut aç ve videoyu aktar").is_none());
        assert_eq!(
            detect_direct_launch_app("paint aç"),
            Some(("paint".to_string(), "Paint".to_string()))
        );
        assert_eq!(
            detect_direct_launch_app("Painti aç"),
            Some(("paint".to_string(), "Paint".to_string()))
        );
        assert_eq!(
            detect_direct_launch_app("not defteri aç"),
            Some(("notepad".to_string(), "Not Defteri".to_string()))
        );
        assert_eq!(
            detect_direct_launch_app("hesap makinesini aç"),
            Some(("calc".to_string(), "Hesap Makinesi".to_string()))
        );
        assert_eq!(
            detect_direct_launch_app("chromu aç"),
            Some(("chrome".to_string(), "Chrome".to_string()))
        );
        assert_eq!(
            detect_direct_launch_app("Denetim Masasını aç"),
            Some(("control panel".to_string(), "Denetim Masası".to_string()))
        );
        assert!(detect_direct_open_url("Chrome aç YouTube'a gir").is_some());
        // Multi-step paint & analytical queries must go to full Computer-Use loop
        assert!(detect_direct_launch_app("paint aç ve daire çiz").is_none());
        assert!(detect_direct_launch_app("not defterine merhaba yaz").is_none());
        assert!(detect_direct_launch_app("denetim masasında kaç program var söyle").is_none());
    }

    #[tokio::test]
    async fn test_mid_flight_steering_cancels_current_step_and_queues_pivot() {
        let coord = SteeringCoordinator::new(true);
        let run = coord.start_run();
        assert!(coord.is_active());
        assert_eq!(run.run_id, 1);

        let token_before = run.step_cancel.clone();
        let batch_before = Arc::clone(&run.batch_cancel);
        assert!(!token_before.is_cancelled());

        coord.steer("Instead open GitHub".to_string()).await;

        assert!(token_before.is_cancelled());
        assert!(batch_before.load(Ordering::SeqCst));
        assert!(coord.is_active());
        assert!(!coord.is_aborted());

        let fresh = coord.current_run_control().unwrap();
        assert!(!fresh.step_cancel.is_cancelled());
        assert!(!fresh.batch_cancel.load(Ordering::SeqCst));
        assert_eq!(coord.pop_steering().as_deref(), Some("Instead open GitHub"));
    }

    #[tokio::test]
    async fn test_new_run_keeps_previous_run_batch_cancel_set_to_true() {
        let coord = SteeringCoordinator::new(true);
        let run1 = coord.start_run();
        let old_batch_flag = Arc::clone(&run1.batch_cancel);
        let old_step_token = run1.step_cancel.clone();

        coord.emergency_stop().await;
        assert!(old_batch_flag.load(Ordering::SeqCst));
        assert!(old_step_token.is_cancelled());

        let run2 = coord.start_run();
        assert_ne!(run1.run_id, run2.run_id);
        assert!(old_batch_flag.load(Ordering::SeqCst));
        assert!(old_step_token.is_cancelled());
        assert!(!run2.batch_cancel.load(Ordering::SeqCst));
        assert!(!run2.step_cancel.is_cancelled());
    }

    #[tokio::test]
    async fn test_guide_mode_switch_cancels_active_autonomous_run_and_confirmation() {
        let coord = SteeringCoordinator::new(true);
        let run = coord.start_run();
        let (_id, rx) = coord.register_confirmation(run.run_id, "Mail".into()).await;

        coord.set_mode(AgentMode::Guide).await;

        assert!(!coord.is_autonomous.load(Ordering::SeqCst));
        assert!(!coord.is_active());
        assert!(run.batch_cancel.load(Ordering::SeqCst));
        assert!(run.step_cancel.is_cancelled());
        assert_eq!(rx.await, Ok(false));
    }

    #[tokio::test]
    async fn expired_confirmation_is_never_acknowledged() {
        let coord = SteeringCoordinator::new(true);
        let run = coord.start_run();
        let (id, rx) = coord
            .register_confirmation(run.run_id, "Editor".into())
            .await;
        drop(rx);
        assert!(!coord.resolve_confirmation(id, true).await);
        let (next, live) = coord
            .register_confirmation(run.run_id, "Editor".into())
            .await;
        assert!(!coord.resolve_confirmation(id, false).await);
        assert!(coord.resolve_confirmation(next, true).await);
        assert!(live.await.unwrap());
    }

    #[tokio::test]
    async fn test_confirmation_requires_exact_id_and_active_run() {
        let coord = SteeringCoordinator::new(true);
        let run = coord.start_run();
        let (conf_id, rx) = coord.register_confirmation(run.run_id, "App".into()).await;

        assert!(!coord.resolve_confirmation(0, true).await);
        assert!(!coord.resolve_confirmation(conf_id + 99, true).await);
        assert!(coord.resolve_confirmation(conf_id, true).await);
        assert_eq!(rx.await, Ok(true));
    }

    #[tokio::test]
    async fn test_confirmation_dropped_on_emergency_stop() {
        let coord = SteeringCoordinator::new(true);
        let run = coord.start_run();
        let (_id, rx) = coord.register_confirmation(run.run_id, "App".into()).await;
        coord.emergency_stop().await;
        assert_eq!(rx.await, Ok(false));
        assert!(!coord.is_active());
    }
}
