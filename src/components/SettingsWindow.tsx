import { version } from "../../package.json";
import { useCallback, useEffect, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  Check,
  Copy,
  KeyRound,
  RotateCcw,
  ShieldCheck,
  Trash2,
} from "lucide-react";
import {
  invokeCmd,
  isTauriRuntime,
  useTauriEvent,
} from "../hooks/useTauriEvents";
import { getCopy } from "../i18n";
import type {
  AgentMode,
  BridgeStatus,
  CaptureFormat,
  ModelSpeed,
  MouseSpeed,
  ProviderKind,
  PublicSettings,
  VoiceEngine,
} from "../types";

const DEFAULT_SETTINGS: PublicSettings = {
  active_provider: "gemini",
  models: {
    gemini: "gemini-2.5-flash",
    openai: "gpt-4.1-mini",
    anthropic: "claude-sonnet-4-5",
    ollama: "qwen2.5vl:7b",
  },
  configured_providers: {},
  masked_keys: {},
  ollama_base_url: "http://127.0.0.1:11434/v1",
  openai_base_url: "https://api.openai.com/v1",
  mode: "guide",
  mouse_speed: "normal",
  model_speed: "balanced",
  custom_instructions: "",
  voice_engine: "auto",
  tts_voice: "auto",
  capture_format: "jpeg",
  language: "tr",
  overlay_style: {
    font_size: "md",
    theme: "dark",
    bg_color: "rgba(22, 22, 24, 0.90)",
    text_color: "#f5f5f7",
    accent_color: "#60a5fa",
    opacity: 0.94,
    position: "bottom-center",
    max_width: 580,
  },
  max_steps: 25,
  confirm_sensitive_actions: true,
  learning_enabled: true,
  voice_reply_enabled: true,
  hands_free_steering: true,
};

const PROVIDER_META: Record<
  ProviderKind,
  { label: string; presets: string[]; needsKey: boolean }
> = {
  gemini: {
    label: "Gemini",
    presets: ["gemini-2.5-flash", "gemini-3.8-flash", "gemini-2.5-pro"],
    needsKey: true,
  },
  chatgpt: {
    label: "ChatGPT",
    presets: ["auto"],
    needsKey: false,
  },
  openai: {
    label: "OpenAI",
    presets: ["gpt-4.1-mini", "gpt-4o", "gpt-4.1"],
    needsKey: true,
  },
  anthropic: {
    label: "Claude",
    presets: ["claude-sonnet-4-5", "claude-3-7-sonnet-latest"],
    needsKey: true,
  },
  ollama: {
    label: "Ollama",
    presets: ["qwen2.5vl:7b", "llama3.2-vision:11b", "llava:latest"],
    needsKey: false,
  },
};

export function SettingsWindow() {
  const [settings, setSettings] = useState<PublicSettings>(DEFAULT_SETTINGS);
  const [draft, setDraft] = useState<PublicSettings>(DEFAULT_SETTINGS);
  const [bridgeStatus, setBridgeStatus] = useState<BridgeStatus | null>(null);
  const [connection, setConnection] = useState<{
    url: string;
    token: string;
  } | null>(null);
  const [mcpMessage, setMcpMessage] = useState("");
  const [checking, setChecking] = useState(false);
  const [codexMessage, setCodexMessage] = useState("");
  const [keyInput, setKeyInput] = useState("");
  const [catalog, setCatalog] = useState<string[] | null>(null);
  const [listing, setListing] = useState(false);
  const [catalogError, setCatalogError] = useState("");
  const [keyBusy, setKeyBusy] = useState(false);
  const [keyError, setKeyError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const [diagnostics, setDiagnostics] = useState<string[]>([]);
  const [learning, setLearning] = useState<string[]>([]);
  const [memoryReset, setMemoryReset] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    invokeCmd<PublicSettings>("get_settings")
      .then((loaded) => {
        setSettings(loaded);
        setDraft(structuredClone(loaded));
      })
      .catch(() => {});
    const refresh = () => {
      void invokeCmd<string[]>("learning_summary")
        .then(setLearning)
        .catch(() => {});
      void invokeCmd<string[]>("diagnostics")
        .then(setDiagnostics)
        .catch(() => {});
    };
    refresh();
    window.addEventListener("focus", refresh);
    invokeCmd<{ url: string; token: string } | null>("mcp_session", {
      enabled: null,
    })
      .then(setConnection)
      .catch(() => {});
    invokeCmd<BridgeStatus>("get_bridge_status")
      .then(setBridgeStatus)
      .catch(() => {});
    return () => window.removeEventListener("focus", refresh);
  }, []);

  const onSettingsUpdated = useCallback(
    (updated: PublicSettings) => {
      setSettings(updated);
      setDraft((prev) => ({
        ...prev,
        mode: prev.mode === settings.mode ? updated.mode : prev.mode,
        mouse_speed:
          prev.mouse_speed === settings.mouse_speed
            ? updated.mouse_speed
            : prev.mouse_speed,
        model_speed:
          prev.model_speed === settings.model_speed
            ? updated.model_speed
            : prev.model_speed,
        voice_reply_enabled:
          prev.voice_reply_enabled === settings.voice_reply_enabled
            ? updated.voice_reply_enabled
            : prev.voice_reply_enabled,
        hands_free_steering:
          prev.hands_free_steering === settings.hands_free_steering
            ? updated.hands_free_steering
            : prev.hands_free_steering,
        tts_voice:
          prev.tts_voice === settings.tts_voice
            ? updated.tts_voice
            : prev.tts_voice,
        confirm_sensitive_actions:
          prev.confirm_sensitive_actions === settings.confirm_sensitive_actions
            ? updated.confirm_sensitive_actions
            : prev.confirm_sensitive_actions,
        configured_providers: updated.configured_providers,
        masked_keys: updated.masked_keys,
      }));
    },
    [settings],
  );

  useTauriEvent<PublicSettings>("settings:updated", onSettingsUpdated);

  const t = getCopy(draft.language);
  const activeProv = draft.active_provider;
  const meta = PROVIDER_META[activeProv];
  const tr = draft.language === "tr";
  const quickKey = activeProv + ".fast";
  const checkLogin = async () => {
    setChecking(true);
    try {
      await invokeCmd("codex_status");
      setCodexMessage(tr ? "ChatGPT oturumu açık." : "Signed in with ChatGPT.");
    } catch (error) {
      setCodexMessage(
        tr
          ? "Güncel Codex CLI kurulumunu kontrol edin ve terminalde codex login ile ChatGPT oturumu açın."
          : String(error),
      );
    } finally {
      setChecking(false);
    }
  };
  const changeMcp = async () => {
    setMcpMessage("");
    try {
      setConnection(
        await invokeCmd<{ url: string; token: string } | null>("mcp_session", {
          enabled: !connection,
        }),
      );
    } catch (error) {
      setMcpMessage(String(error));
    }
  };
  const copyMcp = async (value: string) => {
    try {
      await navigator.clipboard.writeText(value);
      setMcpMessage(tr ? "Kopyalandı" : "Copied");
      setTimeout(() => setMcpMessage(""), 1800);
    } catch {
      setMcpMessage(tr ? "Panoya erişilemedi." : "Clipboard unavailable.");
    }
  };
  const currentModel = draft.models[activeProv] ?? meta.presets[0];
  const isConfigured = settings.configured_providers[activeProv] ?? false;
  const maskedKey = settings.masked_keys[activeProv];

  const setModel = (model: string) => {
    setDraft((prev) => ({
      ...prev,
      models: { ...prev.models, [activeProv]: model },
    }));
  };

  const loadModels = async () => {
    setListing(true);
    setCatalogError("");
    setCatalog(null);
    try {
      setCatalog(await invokeCmd<string[]>("list_gemini_models"));
    } catch (err) {
      setCatalogError(String(err) === "key"
        ? (tr ? "Kayıtlı anahtarı ve API erişimini kontrol et." : "Check your saved key and API access.")
        : (tr ? "Liste alınamadı. Tekrar dene." : "Could not load models. Try again."));
    } finally {
      setListing(false);
    }
  };

  const hideWindow = async () => {
    if (!isTauriRuntime()) return;
    await getCurrentWindow()
      .hide()
      .catch(() => {});
  };

  const handleSaveKey = async () => {
    if (!keyInput.trim()) return;
    setCatalog(null);
    setCatalogError("");
    setKeyBusy(true);
    setKeyError(null);
    try {
      const updated = await invokeCmd<PublicSettings>("set_api_key", {
        provider: activeProv,
        apiKey: keyInput.trim(),
      });
      setSettings(updated);
      setKeyInput("");
    } catch (err) {
      setKeyError(err instanceof Error ? err.message : String(err));
    } finally {
      setKeyBusy(false);
    }
  };

  const handleRemoveKey = async () => {
    setCatalog(null);
    setCatalogError("");
    setKeyBusy(true);
    setKeyError(null);
    try {
      const updated = await invokeCmd<PublicSettings>("delete_api_key", {
        provider: activeProv,
      });
      setSettings(updated);
    } catch (err) {
      setKeyError(err instanceof Error ? err.message : String(err));
    } finally {
      setKeyBusy(false);
    }
  };

  const handlePreviewOverlay = async () => {
    if (!isTauriRuntime()) return;
    await invokeCmd("preview_overlay_style", {
      style: draft.overlay_style,
      language: draft.language,
    }).catch(() => {});
  };

  const handleCopyToken = async () => {
    if (!bridgeStatus?.token) return;
    await navigator.clipboard.writeText(bridgeStatus.token);
    setCopied(true);
    setTimeout(() => setCopied(false), 1800);
  };

  const handleResetMemory = async () => {
    if (!isTauriRuntime()) return;
    try {
      await invokeCmd("clear_session");
      setLearning([]);
      setDiagnostics([]);
    } catch (err) {
      setSaveError(String(err));
      return;
    }
    setMemoryReset(true);
    setTimeout(() => setMemoryReset(false), 2000);
  };

  const handleSave = async () => {
    setSaving(true);
    setSaveError(null);
    try {
      const patch = {
        active_provider: draft.active_provider,
        models: draft.models,
        ollama_base_url: draft.ollama_base_url,
        openai_base_url: draft.openai_base_url,
        mode: draft.mode,
        mouse_speed: draft.mouse_speed,
        model_speed: draft.model_speed,
        custom_instructions: draft.custom_instructions,
        voice_engine: draft.voice_engine,
        tts_voice: draft.tts_voice,
        capture_format: draft.capture_format,
        language: draft.language,
        overlay_style: draft.overlay_style,
        max_steps: draft.max_steps,
        learning_enabled: draft.learning_enabled,
        confirm_sensitive_actions: draft.confirm_sensitive_actions,
        voice_reply_enabled: draft.voice_reply_enabled,
        hands_free_steering: draft.hands_free_steering,
      };
      const saved = await invokeCmd<PublicSettings>("save_settings_cmd", {
        settings: patch,
      });
      setSettings(saved);
      setDraft(structuredClone(saved));
      await hideWindow();
    } catch (err) {
      setSaveError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="h-full min-h-0 w-full bg-[#141417] text-[#f5f5f7] flex flex-col">
      <div className="flex-1 min-h-0 overflow-y-auto opendive-scroll px-5 py-4 space-y-4">
        <div className="flex items-center gap-2 text-sm font-medium">
          OpenDive
          <span className="rounded bg-teal-300/10 px-2 py-0.5 text-xs text-teal-200">
            {version.includes("-") ? "TEST " : "v"}{version}
          </span>
        </div>
        {/* Top Row: Mode & Language */}
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <div className="space-y-1.5">
            <label className="text-[11px] font-medium text-white/60">
              {t.modeLabel}
            </label>
            <div className="grid grid-cols-2 gap-1 p-1 rounded-xl bg-white/[0.04] border border-white/[0.08]">
              {(["autonomous", "guide"] as AgentMode[]).map((m) => (
                <button
                  key={m}
                  type="button"
                  title={m === "guide" ? t.guideTooltip : t.autonomousTooltip}
                  onClick={() => setDraft((prev) => ({ ...prev, mode: m }))}
                  className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition ${
                    draft.mode === m
                      ? "bg-white text-[#111113] shadow-sm"
                      : "text-white/60 hover:text-white hover:bg-white/[0.05]"
                  }`}
                >
                  {m === "guide" ? t.guideMode : t.autonomousMode}
                </button>
              ))}
            </div>
          </div>

          <div className="space-y-1.5">
            <label className="text-[11px] font-medium text-white/60">
              {t.languageLabel}
            </label>
            <div className="grid grid-cols-2 gap-1 p-1 rounded-xl bg-white/[0.04] border border-white/[0.08]">
              {[
                { code: "tr", label: "Türkçe" },
                { code: "en", label: "English" },
              ].map((lang) => (
                <button
                  key={lang.code}
                  type="button"
                  onClick={() =>
                    setDraft((prev) => ({ ...prev, language: lang.code }))
                  }
                  className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition ${
                    draft.language === lang.code
                      ? "bg-white text-[#111113] shadow-sm"
                      : "text-white/60 hover:text-white hover:bg-white/[0.05]"
                  }`}
                >
                  {lang.label}
                </button>
              ))}
            </div>
          </div>
        </div>

        {/* Behavior Switches: TTS Voice Replies + Hands-Free Barge-In + Optional Sensitive Confirmation */}
        <div className="grid grid-cols-1 sm:grid-cols-3 gap-2.5">
          <label className="flex items-center justify-between gap-2 rounded-xl border border-white/[0.08] bg-white/[0.03] px-3 py-2 cursor-pointer">
            <div className="min-w-0">
              <p className="text-xs font-medium text-white/90">
                {t.voiceReplyLabel}
              </p>
              <p className="text-[10px] text-white/45 truncate">
                {t.voiceReplyHint}
              </p>
            </div>
            <input
              type="checkbox"
              checked={draft.voice_reply_enabled}
              onChange={(e) =>
                setDraft((prev) => ({
                  ...prev,
                  voice_reply_enabled: e.target.checked,
                }))
              }
              className="w-4 h-4 accent-white shrink-0"
            />
          </label>

          <label className="flex items-center justify-between gap-2 rounded-xl border border-white/[0.08] bg-white/[0.03] px-3 py-2 cursor-pointer">
            <div className="min-w-0">
              <p className="text-xs font-medium text-white/90">
                {t.handsFreeBargeLabel}
              </p>
              <p className="text-[10px] text-white/45 truncate">
                {t.handsFreeBargeHint}
              </p>
            </div>
            <input
              type="checkbox"
              checked={draft.hands_free_steering}
              onChange={(e) =>
                setDraft((prev) => ({
                  ...prev,
                  hands_free_steering: e.target.checked,
                }))
              }
              className="w-4 h-4 accent-white shrink-0"
            />
          </label>

          <label className="flex items-center justify-between gap-2 rounded-xl border border-white/[0.08] bg-white/[0.03] px-3 py-2 cursor-pointer">
            <div className="min-w-0">
              <p className="text-xs font-medium text-white/90">
                {t.confirmActionsLabel}
              </p>
              <p className="text-[10px] text-white/45 truncate">
                {t.confirmActionsHint}
              </p>
            </div>
            <input
              type="checkbox"
              checked={draft.confirm_sensitive_actions}
              onChange={(e) =>
                setDraft((prev) => ({
                  ...prev,
                  confirm_sensitive_actions: e.target.checked,
                }))
              }
              className="w-4 h-4 accent-white shrink-0"
            />
          </label>
        </div>

        {/* Provider Tabs */}
        <div className="space-y-1.5">
          <label className="text-[11px] font-medium text-white/60">
            {t.provider}
          </label>
          <div className="grid grid-cols-5 gap-1 p-1 rounded-xl bg-white/[0.04] border border-white/[0.08]">
            {(Object.keys(PROVIDER_META) as ProviderKind[]).map((prov) => (
              <button
                key={prov}
                type="button"
                onClick={() => {
                  setKeyInput("");
                  setKeyError(null);
                  setCodexMessage("");
                  setDraft((prev) => ({
                    ...prev,
                    active_provider: prov,
                    ...(prov === "chatgpt"
                      ? { voice_engine: "text" as const }
                      : {}),
                  }));
                }}
                className={`px-2 py-1.5 rounded-lg text-xs font-medium transition ${
                  activeProv === prov
                    ? "bg-white text-[#111113] shadow-sm"
                    : "text-white/60 hover:text-white hover:bg-white/[0.05]"
                }`}
              >
                {PROVIDER_META[prov].label}
              </button>
            ))}
          </div>
        </div>

        {/* Model + Keychain Secret Management */}
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <div className="space-y-1.5">
            <label className="text-[11px] font-medium text-white/60">
              {t.model}
            </label>
            <input
              value={currentModel}
              onChange={(e) => setModel(e.target.value)}
              className="w-full rounded-xl border border-white/[0.1] bg-black/35 px-3 py-1.5 text-xs text-white focus:outline-none focus:border-white/30"
            />
            <div className="flex flex-wrap gap-1">
              {meta.presets.map((preset) => (
                <button
                  key={preset}
                  type="button"
                  onClick={() => setModel(preset)}
                  className={`px-2 py-0.5 rounded-full text-[10px] border transition ${
                    currentModel === preset
                      ? "border-white/40 bg-white/[0.14] text-white"
                      : "border-white/[0.08] bg-white/[0.03] text-white/55 hover:text-white"
                  }`}
                >
                  {preset}
                </button>
              ))}
            </div>
            {activeProv === "gemini" && isConfigured && (
              <div className="space-y-1 text-[11px] text-white/70">
                <button type="button" className="text-cyan-300 disabled:opacity-50"
                  disabled={listing || keyBusy || !!keyInput.trim()} onClick={loadModels}>
                  {listing ? (tr ? "Yükleniyor…" : "Loading…")
                    : (tr ? "API’den modelleri getir" : "List models from API")}
                </button>
                {catalogError && <p role="alert">{catalogError}</p>}
                {catalog && (catalog.length ? <>
                  <select aria-label={tr ? "Gemini modelleri" : "Gemini models"}
                    className="block w-full rounded bg-zinc-900 p-1 text-white"
                    value={catalog.includes(currentModel) ? currentModel : ""}
                    onChange={e => setModel(e.target.value)}>
                    <option disabled value="">{tr ? "Model seç" : "Select a model"}</option>
                    {catalog.map(id => <option key={id} value={id}>{id}</option>)}
                  </select>
                  <p>{tr ? "Liste metin üreten modelleri gösterir. Görüntü desteği ve kota ayrıca gerekli."
                    : "Text generation candidates. Screen input support and quota are also required."}</p>
                </> : <p>{tr ? "Uygun model bulunamadı." : "No matching models found."}</p>)}
              </div>
            )}
          </div>

          {activeProv === "chatgpt" ? (
            <div className="space-y-2 text-[11px] text-white/70">
              <p>
                {tr
                  ? "Codex CLI üzerinden ChatGPT planını kullanın. Terminalde codex login ile giriş yapın. Ekran görüntüsü ve görev Codex’e gönderilir. Ses için ayrı bir hizmet seçebilirsiniz."
                  : "Use your ChatGPT plan through Codex CLI. Run codex login in a terminal. Codex receives your screen and task. Voice requires a separate service."}
              </p>
              <button
                type="button"
                disabled={checking}
                onClick={() => void checkLogin()}
                className="rounded-lg bg-white/10 px-3 py-2 text-white disabled:opacity-50"
              >
                {checking ? "…" : tr ? "Oturumu kontrol et" : "Check sign-in"}
              </button>
              <p role="status">{codexMessage}</p>
            </div>
          ) : (
            <div className="space-y-1.5">
              <div className="flex items-center justify-between gap-2">
                <label className="text-[11px] font-medium text-white/60">
                  {t.apiKey}
                </label>
                <span
                  className={`flex items-center gap-1 text-[10px] ${
                    isConfigured ? "text-emerald-400" : "text-white/40"
                  }`}
                >
                  <ShieldCheck className="w-3 h-3 shrink-0" />
                  {isConfigured
                    ? `${t.keychainStored}${maskedKey ? ` (${maskedKey})` : ""}`
                    : t.keychainEmpty}
                </span>
              </div>

              <div className="flex items-center gap-1.5">
                <input
                  type="password"
                  value={keyInput}
                  onChange={(e) => setKeyInput(e.target.value)}
                  placeholder={
                    isConfigured
                      ? "•••••• (replace)"
                      : meta.needsKey
                        ? "sk-... / AIza..."
                        : "Optional"
                  }
                  className="flex-1 min-w-0 rounded-xl border border-white/[0.1] bg-black/35 px-2.5 py-1.5 text-xs text-white placeholder:text-white/30 focus:outline-none focus:border-white/30"
                />
                <button
                  type="button"
                  disabled={!keyInput.trim() || keyBusy}
                  onClick={() => void handleSaveKey()}
                  className="flex items-center gap-1 shrink-0 px-2.5 py-1.5 rounded-xl bg-white text-[#111113] text-[11px] font-semibold disabled:opacity-35 hover:bg-white/90 transition"
                >
                  <KeyRound className="w-3 h-3" />
                  {t.saveKey}
                </button>
                {isConfigured && (
                  <button
                    type="button"
                    disabled={keyBusy}
                    onClick={() => void handleRemoveKey()}
                    title={t.removeKey}
                    className="p-1.5 rounded-xl border border-white/[0.1] bg-white/[0.04] text-white/60 hover:text-rose-400 transition shrink-0"
                  >
                    <Trash2 className="w-3.5 h-3.5" />
                  </button>
                )}
              </div>
              <p className="text-[10px] text-white/40 leading-relaxed">
                {t.byokNotice}
              </p>
              {keyError && (
                <p className="text-[10px] text-rose-400">{keyError}</p>
              )}
            </div>
          )}
        </div>
        {draft.model_speed === "fastest" && (
          <label className="block text-[11px] text-white/65">
            {tr
              ? "Hızlı karar modeli · isteğe bağlı"
              : "Quick decision model · optional"}
            <input
              className="block w-full mt-1 mb-1 rounded-xl border border-white/10 bg-black/35 px-3 py-1.5 text-xs text-white"
              value={draft.models[quickKey] ?? ""}
              maxLength={90}
              placeholder={tr ? "Yalnızca yerel kurallar" : "Local rules only"}
              onChange={(e) =>
                setDraft({
                  ...draft,
                  models: { ...draft.models, [quickKey]: e.target.value },
                })
              }
            />
            {tr
              ? "Basit komutlar önce cihazda çözülür. Belirsiz düğmeler için aynı sağlayıcıdan ikinci bir model seçebilirsiniz. Ek kullanım oluşabilir."
              : "Simple commands run locally first. An optional second model from the same provider can identify ambiguous controls. Extra usage may apply."}
          </label>
        )}

        {/* HTTPS / Localhost URLs */}
        {(activeProv === "ollama" || activeProv === "openai") && (
          <div className="space-y-1">
            <label className="text-[11px] font-medium text-white/60">
              {activeProv === "ollama" ? t.ollamaUrl : t.openaiUrl}
            </label>
            <input
              value={
                activeProv === "ollama"
                  ? draft.ollama_base_url
                  : draft.openai_base_url
              }
              onChange={(e) => {
                const val = e.target.value;
                setDraft((prev) =>
                  activeProv === "ollama"
                    ? { ...prev, ollama_base_url: val }
                    : { ...prev, openai_base_url: val },
                );
              }}
              className="w-full rounded-xl border border-white/[0.1] bg-black/35 px-3 py-1.5 text-xs text-white focus:outline-none focus:border-white/30"
            />
          </div>
        )}

        {/* Voice, Model Speed, Mouse Speed, Capture Format */}
        <div className="grid grid-cols-2 gap-2.5">
          <div className="space-y-1">
            <label className="text-[10px] text-white/55">{t.voiceEngine}</label>
            <select
              value={draft.voice_engine}
              onChange={(e) =>
                setDraft((prev) => ({
                  ...prev,
                  voice_engine: e.target.value as VoiceEngine,
                }))
              }
              className="w-full rounded-xl border border-white/[0.1] bg-[#1e1e22] px-2.5 py-1.5 text-xs text-white"
            >
              <option value="auto">{t.voiceAuto}</option>
              <option value="gemini">Gemini Audio</option>
              <option value="whisper">OpenAI Whisper</option>
              <option value="webspeech">Web Speech</option>
              <option value="text">
                {draft.language === "tr"
                  ? "Yalnızca metin · ses kapalı"
                  : "Text only · voice off"}
              </option>
            </select>
          </div>

          <div className="space-y-1">
            <label className="text-[10px] text-white/55">{t.modelSpeed}</label>
            <select
              value={draft.model_speed}
              onChange={(e) =>
                setDraft((prev) => ({
                  ...prev,
                  model_speed: e.target.value as ModelSpeed,
                }))
              }
              className="w-full rounded-xl border border-white/[0.1] bg-[#1e1e22] px-2.5 py-1.5 text-xs text-white"
            >
              <option value="balanced">{t.modelSpeedBalanced}</option>
              <option value="fastest">{t.modelSpeedFastest}</option>
            </select>
          </div>

          <div className="space-y-1">
            <label className="text-[10px] text-white/55">{t.speed}</label>
            <select
              value={draft.mouse_speed}
              onChange={(e) =>
                setDraft((prev) => ({
                  ...prev,
                  mouse_speed: e.target.value as MouseSpeed,
                }))
              }
              className="w-full rounded-xl border border-white/[0.1] bg-[#1e1e22] px-2.5 py-1.5 text-xs text-white"
            >
              <option value="slow">{t.speedSlow}</option>
              <option value="normal">{t.speedNormal}</option>
              <option value="fast">{t.speedFast}</option>
              <option value="ultra">{t.speedUltra}</option>
            </select>
          </div>

          <div className="space-y-1">
            <label className="text-[10px] text-white/55">
              {t.captureFormat}
            </label>
            <select
              value={draft.capture_format}
              onChange={(e) =>
                setDraft((prev) => ({
                  ...prev,
                  capture_format: e.target.value as CaptureFormat,
                }))
              }
              className="w-full rounded-xl border border-white/[0.1] bg-[#1e1e22] px-2.5 py-1.5 text-xs text-white"
            >
              <option value="jpeg">JPEG</option>
              <option value="webp">WebP</option>
            </select>
          </div>
        </div>

        {/* Neural Assistant Voice */}
        <div className="space-y-1">
          <label className="text-[10px] text-white/55">{t.ttsVoice}</label>
          <select
            value={draft.tts_voice}
            onChange={(e) =>
              setDraft((prev) => ({
                ...prev,
                tts_voice: e.target.value,
              }))
            }
            className="w-full rounded-xl border border-white/[0.1] bg-[#1e1e22] px-2.5 py-1.5 text-xs text-white"
          >
            <option value="auto">{t.ttsVoiceAuto}</option>
            <optgroup label="Gemini 3.8 Neural">
              <option value="Aoede">Aoede (Natural &amp; Warm)</option>
              <option value="Kore">Kore (Clear &amp; Firm)</option>
              <option value="Puck">Puck (Upbeat)</option>
              <option value="Zephyr">Zephyr (Bright)</option>
              <option value="Charon">Charon (Calm)</option>
              <option value="Sulafat">Sulafat (Warm)</option>
            </optgroup>
            <optgroup label="OpenAI Neural">
              <option value="coral">coral (Natural)</option>
              <option value="nova">nova (Warm)</option>
              <option value="sage">sage (Calm)</option>
              <option value="alloy">alloy (Balanced)</option>
              <option value="ash">ash (Clear)</option>
            </optgroup>
          </select>
        </div>

        {/* Skydive Custom Instructions */}
        <div className="space-y-1.5">
          <label className="text-[11px] font-medium text-white/60">
            {t.customInstructions}
          </label>
          <textarea
            rows={2}
            maxLength={1500}
            value={draft.custom_instructions}
            onChange={(e) =>
              setDraft((prev) => ({
                ...prev,
                custom_instructions: e.target.value,
              }))
            }
            placeholder={t.customInstructionsPlaceholder}
            className="w-full rounded-xl border border-white/[0.1] bg-black/35 px-3 py-2 text-xs text-white placeholder:text-white/30 focus:outline-none focus:border-white/30 resize-none"
          />
        </div>

        {/* Overlay Appearance */}
        <div className="rounded-xl border border-white/[0.08] bg-white/[0.03] p-3 space-y-2">
          <div className="flex items-center justify-between">
            <span className="text-[11px] font-medium text-white/70">
              {t.overlayTheme}
            </span>
            <button
              type="button"
              onClick={() => void handlePreviewOverlay()}
              className="text-[11px] text-white/80 hover:text-white underline"
            >
              {t.testOverlay}
            </button>
          </div>
          <div className="grid grid-cols-3 gap-2">
            <select
              value={draft.overlay_style.theme ?? "dark"}
              onChange={(e) =>
                setDraft((prev) => ({
                  ...prev,
                  overlay_style: {
                    ...prev.overlay_style,
                    theme: e.target.value,
                  },
                }))
              }
              className="rounded-lg border border-white/[0.1] bg-[#1e1e22] px-2 py-1.5 text-xs text-white"
            >
              <option value="dark">Dark</option>
              <option value="glass">Glass</option>
              <option value="light">Light</option>
              <option value="high-contrast">High Contrast</option>
            </select>
            <select
              value={draft.overlay_style.font_size ?? "md"}
              onChange={(e) =>
                setDraft((prev) => ({
                  ...prev,
                  overlay_style: {
                    ...prev.overlay_style,
                    font_size: e.target.value,
                  },
                }))
              }
              className="rounded-lg border border-white/[0.1] bg-[#1e1e22] px-2 py-1.5 text-xs text-white"
            >
              <option value="sm">Small</option>
              <option value="md">Medium</option>
              <option value="lg">Large</option>
              <option value="xl">Extra Large</option>
            </select>
            <select
              value={draft.overlay_style.position ?? "bottom-center"}
              onChange={(e) =>
                setDraft((prev) => ({
                  ...prev,
                  overlay_style: {
                    ...prev.overlay_style,
                    position: e.target.value,
                  },
                }))
              }
              className="rounded-lg border border-white/[0.1] bg-[#1e1e22] px-2 py-1.5 text-xs text-white"
            >
              <option value="top-left">Top Left</option>
              <option value="top-center">Top Center</option>
              <option value="top-right">Top Right</option>
              <option value="bottom-left">Bottom Left</option>
              <option value="bottom-center">Bottom Center</option>
              <option value="bottom-right">Bottom Right</option>
            </select>
          </div>
        </div>

        <section className="space-y-2 text-xs rounded-xl border border-white/10 p-3">
          <label className="flex gap-2 items-center">
            <input
              type="checkbox"
              checked={draft.learning_enabled}
              onChange={(e) =>
                setDraft({ ...draft, learning_enabled: e.target.checked })
              }
            />
            {draft.language === "tr"
              ? "Uygulamaya göre süreleri ve düğme tercihlerini öğren"
              : "Learn app timings and button preferences on this device"}
          </label>
          <p className="text-white/65">
            {draft.language === "tr"
              ? "Süreler cihazda saklanır. Yeniden onayladığınız düğme eşleşmeleri özet değerlerle kaydedilir. Her kullanımda onay gerekir. Belleği Sıfırla ile kayıtları silebilirsiniz."
              : "Timings and hashes of reapproved button matches stay on this device. Each suggested click needs approval. Reset Memory clears both."}
          </p>
          <details>
            <summary className="cursor-pointer">
              {draft.language === "tr"
                ? "Son 20 adım · süreler"
                : "Last 20 steps · timing"}
            </summary>
            <p className="text-white/65">
              {draft.language === "tr"
                ? "Görev.adım · işlem · ekran / arayüz / model / uygulama (ms). Hızlı açılışta toplam süre gösterilir."
                : "Task.step · action · screen / UI / model / execution (ms). Shortcuts show total time."}
            </p>
            {diagnostics.map((line, i) => (
              <div key={i} className="break-words font-mono">
                {line}
              </div>
            ))}
          </details>
          {learning.map((row) => (
            <div key={row}>{row}</div>
          ))}
          <label>
            {draft.language === "tr" ? "Adım sınırı" : "Step limit"}{" "}
            <input
              className="w-16 bg-black/30 px-1"
              type="number"
              min="1"
              max="50"
              value={draft.max_steps}
              onChange={(e) =>
                setDraft({ ...draft, max_steps: Number(e.target.value) })
              }
            />
          </label>
          <p className="text-amber-200">
            {draft.language === "tr"
              ? "Ekran seçili modele iletilir. Otomatik ses, kayıtlı Gemini veya OpenAI anahtarlarını kullanabilir."
              : "Screen sent to the selected model. Auto voice may use saved Gemini or OpenAI keys."}
          </p>
        </section>
        <section className="space-y-2 rounded-xl border border-white/10 p-3 text-[11px] text-white/65">
          <div className="flex items-center justify-between">
            <strong className="text-white">
              MCP · {connection ? (tr ? "Açık" : "On") : tr ? "Kapalı" : "Off"}
            </strong>
            <button
              type="button"
              className="rounded-lg bg-white/10 px-3 py-1.5 text-white"
              onClick={() => void changeMcp()}
            >
              {connection
                ? tr
                  ? "Bağlantıyı kapat"
                  : "Disconnect"
                : tr
                  ? "Bu oturumda aç"
                  : "Enable for session"}
            </button>
          </div>
          <p>
            {tr
              ? "Yerel istemci durumu görebilir ve görevi durdurabilir. Her yeni görev ve her ekran paylaşımı için ayrı onay gerekir."
              : "A local client can check status and stop a task. Each task and screenshot requires your approval."}
          </p>
          {connection && (
            <>
              <code className="block select-text">{connection.url}</code>
              <div className="flex gap-2 text-white">
                <button
                  type="button"
                  className="rounded-lg bg-white/10 px-3 py-1.5"
                  onClick={() => void copyMcp(connection.url)}
                >
                  {tr ? "Adresi kopyala" : "Copy URL"}
                </button>
                <button
                  type="button"
                  className="rounded-lg bg-white/10 px-3 py-1.5"
                  onClick={() => void copyMcp(connection.token)}
                >
                  {tr ? "Anahtarı kopyala" : "Copy token"}
                </button>
              </div>
              <p>
                {tr
                  ? "Bearer anahtarını gizli tutun ve kullandıktan sonra panoyu temizleyin."
                  : "Keep the bearer token private. Clear the clipboard after use."}
              </p>
            </>
          )}
          <p role="status">{mcpMessage}</p>
        </section>
        {/* Phase 2 WebSocket Bridge */}
        {bridgeStatus && (
          <div className="flex items-center justify-between gap-2 rounded-xl border border-white/[0.08] bg-white/[0.03] px-3 py-2 text-[11px]">
            <div className="truncate text-white/60">
              <span className="font-medium text-white/85">
                {t.bridgeReady}:
              </span>{" "}
              <code className="text-white/75">{bridgeStatus.url}</code>
            </div>
            <button
              type="button"
              onClick={() => void handleCopyToken()}
              className="flex items-center gap-1 shrink-0 rounded-lg border border-white/[0.12] bg-white/[0.06] px-2.5 py-1 text-[10px] hover:bg-white/[0.12] transition"
            >
              {copied ? (
                <>
                  <Check className="w-3 h-3 text-emerald-400" />
                  {t.copied}
                </>
              ) : (
                <>
                  <Copy className="w-3 h-3 text-white/75" />
                  {t.copyToken}
                </>
              )}
            </button>
          </div>
        )}

        {saveError && <p className="text-[11px] text-rose-400">{saveError}</p>}
      </div>

      {/* Footer Actions */}
      <div className="shrink-0 border-t border-white/[0.08] bg-[#121215] px-5 py-3 flex items-center justify-between gap-2">
        <button
          type="button"
          onClick={() => void handleResetMemory()}
          className="flex items-center gap-1.5 px-3 py-1.5 rounded-full border border-white/[0.1] bg-white/[0.03] text-xs text-white/75 hover:text-white hover:bg-white/[0.08] transition"
        >
          {memoryReset ? (
            <>
              <Check className="w-3.5 h-3.5 text-emerald-400" />
              <span className="text-emerald-300">{t.memoryResetDone}</span>
            </>
          ) : (
            <>
              <RotateCcw className="w-3.5 h-3.5 text-white/65" />
              <span>{t.resetMemory}</span>
            </>
          )}
        </button>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => void hideWindow()}
            className="px-3.5 py-1.5 rounded-full border border-white/[0.12] text-xs text-white/75 hover:bg-white/[0.06] transition"
          >
            {t.close}
          </button>
          <button
            type="button"
            disabled={saving}
            onClick={() => void handleSave()}
            className="px-5 py-1.5 rounded-full bg-white text-[#111113] text-xs font-semibold hover:bg-white/90 transition disabled:opacity-50"
          >
            {t.save}
          </button>
        </div>
      </div>
    </div>
  );
}
