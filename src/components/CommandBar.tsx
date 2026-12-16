import { version } from "../../package.json";
import { useCallback, useEffect, useRef, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Square, Volume2, X } from "lucide-react";
import { getCopy } from "../i18n";
import {
  invokeCmd,
  isTauriRuntime,
  useTauriEvent,
} from "../hooks/useTauriEvents";
import { useVoiceInput } from "../hooks/useVoiceInput";
import { useVoiceOutput } from "../hooks/useVoiceOutput";
import type {
  AgentErrorEvent,
  AgentReplyEvent,
  AgentSnapshot,
  AgentStatus,
  ConfirmationRequestEvent,
  PublicSettings,
  StatusEvent,
} from "../types";

// Provider responses can contain a whole action plan even in a text field.
// Keep it out of the voice bubble, speech synthesis and error cards.
function hasActionPayload(value: string): boolean {
  return /["'](?:type|actions|run_shell|command)["']\s*:|\b(?:powershell|pwsh|cmd(?:\.exe)?)\s+[-/]|\x60{3}|\b(?:run_shell|type_text|draw_clock|launch_app|click_element)\b/i.test(value);
}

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

function buildWaveRingPath(
  cx: number,
  cy: number,
  baseR: number,
  bands: [number, number, number, number],
  audioLevel: number,
  phase: number,
  amplitudeScale: number,
): string {
  const n = 24;
  const pts: [number, number][] = [];
  const activeEnergy = 0.22 + audioLevel * 1.05;
  for (let i = 0; i < n; i++) {
    const theta = (i / n) * Math.PI * 2;
    const bA = bands[i % 4];
    const bB = bands[(i + 1) % 4];
    const bandBlend = bA * 0.65 + bB * 0.35;
    const wave =
      Math.sin(theta * 3 + phase) * 0.55 + Math.cos(theta * 2 - phase) * 0.45;
    const radius =
      baseR +
      activeEnergy *
        amplitudeScale *
        (0.35 + bandBlend * 1.15) *
        (0.65 + 0.35 * wave);
    pts.push([cx + Math.cos(theta) * radius, cy + Math.sin(theta) * radius]);
  }
  let d = "";
  for (let i = 0; i < n; i++) {
    const curr = pts[i];
    const next = pts[(i + 1) % n];
    const midX = (curr[0] + next[0]) / 2;
    const midY = (curr[1] + next[1]) / 2;
    if (i === 0) {
      const prev = pts[n - 1];
      const startX = (prev[0] + curr[0]) / 2;
      const startY = (prev[1] + curr[1]) / 2;
      d += `M ${startX.toFixed(1)} ${startY.toFixed(1)} `;
    }
    d += `Q ${curr[0].toFixed(1)} ${curr[1].toFixed(1)} ${midX.toFixed(1)} ${midY.toFixed(1)} `;
  }
  return `${d}Z`;
}

export function CommandBar() {
  const [settings, setSettings] = useState<PublicSettings>(DEFAULT_SETTINGS);
  const [status, setStatus] = useState<AgentStatus>("idle");
  const [active, setActive] = useState(false);
  const [phaseDetail, setPhaseDetail] = useState("");
  const [typing, setTyping] = useState(false);
  const [typed, setTyped] = useState("");
  const [replyText, setReplyText] = useState("");
  const [confirmation, setConfirmation] =
    useState<ConfirmationRequestEvent | null>(null);
  const resolving = useRef<ConfirmationRequestEvent | null>(null);
  const [errorText, setErrorText] = useState<string | null>(null);

  const settingsRef = useRef(settings);
  settingsRef.current = settings;
  const activeRef = useRef(false);
  activeRef.current = active;
  const confirmationRef = useRef<ConfirmationRequestEvent | null>(null);
  confirmationRef.current = confirmation;
  const lastEscRef = useRef<number>(0);
  const shrinkTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const dragRef = useRef<{ x: number; y: number; dragged: boolean } | null>(
    null,
  );

  const t = getCopy(settings.language);
  const { speaking, speak, stopSpeaking } = useVoiceOutput(settings.language);
  const speakingRef = useRef(speaking);
  speakingRef.current = speaking;

  useEffect(() => {
    if (!isTauriRuntime()) return;
    invokeCmd<PublicSettings>("get_settings")
      .then(setSettings)
      .catch(() => {});
    invokeCmd<AgentSnapshot>("get_agent_snapshot")
      .then((snap) => {
        setStatus(snap.status);
        setActive(snap.active);
        setPhaseDetail(snap.detail ?? "");
      })
      .catch(() => {});
  }, []);

  const submitVoiceCommand = useCallback(
    async (raw: string, source = "voice") => {
      const prompt = raw.trim();
      if (!prompt || !isTauriRuntime()) return;
      setErrorText(null);
      setConfirmation(null);

      if (activeRef.current) {
        setPhaseDetail(
          settingsRef.current.language === "en"
            ? "Steering..."
            : "Yönlendiriliyor...",
        );
        await invokeCmd("steer_agent", { prompt, source }).catch((err) => {
          setErrorText(err instanceof Error ? err.message : String(err));
        });
      } else {
        setReplyText("");
        setActive(true);
        setStatus("capturing");
        setPhaseDetail(t.statusLabels.capturing);
        await invokeCmd<boolean>("submit_prompt", {
          prompt,
          source,
        }).catch((err) => {
          setActive(false);
          setStatus("error");
          setPhaseDetail("");
          setErrorText(err instanceof Error ? err.message : String(err));
        });
      }
    },
    [t.statusLabels.capturing],
  );

  const hasCloudVoiceKey = Boolean(
    settings.configured_providers.gemini ||
      settings.configured_providers.openai,
  );

  const {
    listening,
    transcribing,
    interimText,
    voiceError,
    audioLevel,
    bands,
    toggleVoice: startVoice,
    cancelVoice,
  } = useVoiceInput({
    voiceEngine: settings.voice_engine,
    language: settings.language,
    hasCloudVoiceKey,
    bargeInEnabled:
      settings.voice_engine !== "text" &&
      active &&
      settings.hands_free_steering &&
      hasCloudVoiceKey,
    bargeInBlocked: speaking || Boolean(confirmation),
    onTranscriptReady: (transcript) => {
      void submitVoiceCommand(transcript);
    },
    onBeforeStart: () => {
      stopSpeaking();
      setErrorText(null);
    },
  });

  useEffect(() => {
    if (settings.voice_engine === "text") {
      cancelVoice();
      stopSpeaking();
    }
  }, [settings.voice_engine, cancelVoice, stopSpeaking]);
  const toggleVoice = () =>
    settings.voice_engine === "text" ? setTyping(true) : startVoice();
  const toggleVoiceRef = useRef(toggleVoice);
  toggleVoiceRef.current = toggleVoice;

  const hasUnderlayCard = Boolean(
    typing ||
      confirmation ||
      errorText ||
      listening ||
      transcribing ||
      active ||
      replyText,
  );

  const isLongReply = Boolean(replyText && replyText.length > 90 && !active);

  // Instant expand + 200ms debounced shrink so handoffs between listening -> transcribing -> working never flicker
  useEffect(() => {
    if (!isTauriRuntime()) return;
    if (shrinkTimerRef.current) {
      clearTimeout(shrinkTimerRef.current);
      shrinkTimerRef.current = null;
    }
    if (hasUnderlayCard) {
      const width = isLongReply ? 436 : 380;
      const height = confirmation ? 356 : isLongReply ? 330 : 224;
      void invokeCmd("resize_command_bar", {
        width,
        height,
      }).catch(() => {});
    } else {
      shrinkTimerRef.current = setTimeout(() => {
        shrinkTimerRef.current = null;
        void invokeCmd("resize_command_bar", {
          width: 136,
          height: 136,
        }).catch(() => {});
      }, 200);
    }
    return () => {
      if (shrinkTimerRef.current) {
        clearTimeout(shrinkTimerRef.current);
        shrinkTimerRef.current = null;
      }
    };
  }, [hasUnderlayCard, confirmation, isLongReply]);

  // Auto-clear transient errors after 8s
  useEffect(() => {
    if (!errorText) return;
    const timer = setTimeout(() => setErrorText(null), 8000);
    return () => clearTimeout(timer);
  }, [errorText]);

  // Surface voice errors neatly beneath orb
  useEffect(() => {
    if (voiceError) {
      setErrorText(voiceError);
    }
  }, [voiceError]);

  // Keep long detailed answers visible 25s (short answers 12s) after speech finishes
  useEffect(() => {
    if (!replyText || active || speaking || listening || transcribing) return;
    const stayMs = replyText.length > 90 ? 25000 : 12000;
    const timer = setTimeout(() => setReplyText(""), stayMs);
    return () => clearTimeout(timer);
  }, [replyText, active, speaking, listening, transcribing]);

  const handleStop = useCallback(async () => {
    cancelVoice();
    stopSpeaking();
    setConfirmation(null);
    setActive(false);
    setStatus("idle");
    setPhaseDetail("");
    if (isTauriRuntime()) {
      await invokeCmd("emergency_stop").catch(() => {});
    }
  }, [stopSpeaking, cancelVoice]);

  const handleConfirm = useCallback(async (approved: boolean) => {
    const req = confirmationRef.current;
    if (!req || resolving.current === req) return;
    resolving.current = req;
    try {
      const accepted = !isTauriRuntime() || await invokeCmd<boolean>(
        req.run_id === 0 ? "resolve_mcp" : "resolve_confirmation",
        { id: req.id, approved },
      );
      if (confirmationRef.current !== req) return;
      setConfirmation(prev => prev === req ? null : prev);
      if (!accepted) {
        setErrorText(settingsRef.current.language === "tr"
          ? "Bu onayın süresi doldu. İşlem yapılmadı."
          : "This approval expired. No action was sent.");
      } else if (!approved) {
        setActive(false);
        setStatus("idle");
        setPhaseDetail("");
      }
    } catch {
      // A failed IPC connection must not silently consume the decision.
      const warning = settingsRef.current.language === "tr"
        ? "Onay iletilemedi. Tekrar dene veya iptal et."
        : "Could not send your choice. Retry or cancel.";
      setConfirmation(prev => prev === req
        ? { ...req, reasons: [...new Set([...req.reasons, warning])] } : prev);
    } finally {
      if (resolving.current === req) resolving.current = null;
    }
  }, []);

  const onSettingsUpdated = useCallback((s: PublicSettings) => {
    setSettings(s);
  }, []);

  const onToggleVoiceShortcut = useCallback(() => {
    if (speakingRef.current) {
      stopSpeaking();
    }
    toggleVoiceRef.current();
  }, [stopSpeaking, cancelVoice]);

  const onStatus = useCallback((ev: StatusEvent) => {
    setStatus(ev.status);
    setActive(ev.active);
    setPhaseDetail(ev.detail && !hasActionPayload(ev.detail) ? ev.detail : "");
    if (!ev.active && ev.status === "idle") {
      setConfirmation(null);
    }
  }, []);

  const onAgentReply = useCallback(
    (ev: AgentReplyEvent) => {
      if (ev.text?.trim() && !hasActionPayload(ev.text)) {
        setReplyText(ev.text.trim());
        if (
          ev.speak &&
          settingsRef.current.voice_engine !== "text" &&
          settingsRef.current.voice_reply_enabled
        ) {
          speak(ev.text.trim());
        }
      }
    },
    [speak],
  );

  const onConfirmationRequired = useCallback((ev: ConfirmationRequestEvent) => {
    setConfirmation(ev);
    setErrorText(null);
  }, []);

  const onConfirmationCleared = useCallback(() => {
    setConfirmation(null);
  }, []);

  const onStopped = useCallback(() => {
    cancelVoice();
    stopSpeaking();
    setActive(false);
    setStatus("idle");
    setPhaseDetail("");
    setConfirmation(null);
  }, [stopSpeaking, cancelVoice]);

  const onAgentError = useCallback((ev: AgentErrorEvent) => {
    setErrorText(hasActionPayload(ev.message)
      ? getCopy(settingsRef.current.language).actionError
      : ev.message);
  }, []);

  useTauriEvent<PublicSettings>("settings:updated", onSettingsUpdated);
  useTauriEvent<void>("command-bar:toggle-voice", onToggleVoiceShortcut);
  useTauriEvent<StatusEvent>("agent:status", onStatus);
  useTauriEvent<AgentReplyEvent>("agent:reply", onAgentReply);
  useTauriEvent<ConfirmationRequestEvent>(
    "agent:confirmation-required",
    onConfirmationRequired,
  );
  useTauriEvent<void>("agent:confirmation-cleared", onConfirmationCleared);
  useTauriEvent<number>(
    "mcp:closed",
    useCallback((id: number) => {
      setConfirmation((prev) =>
        prev?.run_id === 0 && prev.id === id ? null : prev,
      );
    }, []),
  );
  useTauriEvent<unknown>("agent:stopped", onStopped);
  useTauriEvent<AgentErrorEvent>("agent:error", onAgentError);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (
        (e.key === "t" || e.key === "T") &&
        !typing &&
        !confirmationRef.current &&
        !e.metaKey &&
        !e.ctrlKey
      ) {
        e.preventDefault();
        cancelVoice();
        stopSpeaking();
        setTyping(true);
        return;
      }
      if (e.key !== "Escape") return;
      if (typing) {
        setTyping(false);
        return;
      }
      if (confirmationRef.current) {
        e.preventDefault();
        void handleConfirm(false);
        return;
      }
      const now = Date.now();
      if (now - lastEscRef.current < 850 && activeRef.current) {
        e.preventDefault();
        void handleStop();
      }
      lastEscRef.current = now;
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [handleConfirm, handleStop, typing, cancelVoice, stopSpeaking]);

  const handleOrbPointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0 || e.shiftKey) return;
    dragRef.current = { x: e.clientX, y: e.clientY, dragged: false };
  };

  const handleOrbPointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag || drag.dragged) return;
    if (Math.hypot(e.clientX - drag.x, e.clientY - drag.y) > 6) {
      drag.dragged = true;
      dragRef.current = null;
      if (isTauriRuntime()) {
        void getCurrentWindow()
          .startDragging()
          .catch(() => {});
      }
    }
  };

  const handleOrbPointerUp = () => {
    const drag = dragRef.current;
    dragRef.current = null;
    if (drag && !drag.dragged) {
      if (speaking && !listening) {
        stopSpeaking();
      }
      toggleVoice();
    }
  };

  const isWorking = active || transcribing;
  const bubbleText = listening
    ? interimText || (active ? t.voiceSteering : t.voiceListening)
    : transcribing
      ? t.voiceTranscribing
      : active
        ? phaseDetail || t.statusLabels[status]
        : replyText;

  const accentBorder = listening
    ? "border-sky-400/80 shadow-[0_0_28px_rgba(56,189,248,0.48),0_12px_32px_rgba(0,0,0,0.62)]"
    : speaking
      ? "border-blue-300/70 shadow-[0_0_24px_rgba(96,165,250,0.36),0_12px_32px_rgba(0,0,0,0.62)]"
      : isWorking
        ? "border-white/35 shadow-[0_0_24px_rgba(255,255,255,0.22),0_12px_32px_rgba(0,0,0,0.62)]"
        : "border-white/20 hover:border-white/40 shadow-[0_12px_32px_rgba(0,0,0,0.58)]";

  const innerWavePath = listening
    ? buildWaveRingPath(62, 62, 33, bands, audioLevel, 0.4, 5.2)
    : "";
  const outerWavePath = listening
    ? buildWaveRingPath(62, 62, 41, bands, audioLevel, 2.2, 8.2)
    : "";

  return (
    <div className="w-full h-full flex flex-col items-center justify-start pt-0.5 px-2 bg-transparent text-[#f5f5f7] select-none">
      {/* Floating Skydive Animated Dots Orb + Reactive Surrounding Voice Listening Effect */}
      <div className="relative w-[124px] h-[124px] flex items-center justify-center shrink-0">
        {/* Surrounding Skydive Voice Aura & Concentric Sound Waves (Listening) */}
        {listening && (
          <>
            {/* Ambient diffused sky glow aura behind orb */}
            <span
              style={{
                transform: `scale(${1 + audioLevel * 0.46})`,
                opacity: 0.34 + audioLevel * 0.5,
              }}
              className="pointer-events-none absolute w-[72px] h-[72px] rounded-full blur-md bg-gradient-to-tr from-sky-500/45 via-cyan-300/35 to-blue-500/40 transition-transform duration-75"
            />
            {/* Spinning gradient rim right around the orb */}
            <svg
              viewBox="0 0 72 72"
              className="pointer-events-none absolute w-[70px] h-[70px] opendive-aura-spin"
            >
              <defs>
                <linearGradient
                  id="opendiveAuraGrad"
                  x1="0%"
                  y1="0%"
                  x2="100%"
                  y2="100%"
                >
                  <stop offset="0%" stopColor="rgba(125,211,252,0.92)" />
                  <stop offset="50%" stopColor="rgba(255,255,255,0.75)" />
                  <stop offset="100%" stopColor="rgba(56,189,248,0.08)" />
                </linearGradient>
              </defs>
              <circle
                cx="36"
                cy="36"
                r="33.5"
                fill="none"
                stroke="url(#opendiveAuraGrad)"
                strokeWidth="1.8"
                strokeDasharray="138 74"
                strokeLinecap="round"
              />
            </svg>
            {/* Frequency-driven organic SVG wave rings around the orb */}
            <svg
              viewBox="0 0 124 124"
              className="pointer-events-none absolute inset-0 w-[124px] h-[124px]"
            >
              <path
                d={outerWavePath}
                fill="none"
                stroke="rgba(56,189,248,0.34)"
                strokeWidth="1.25"
              />
              <path
                d={innerWavePath}
                fill="none"
                stroke="rgba(186,230,253,0.68)"
                strokeWidth="1.5"
              />
            </svg>
            {/* Staggered expanding sonar ripples around the orb */}
            <span className="pointer-events-none absolute w-[60px] h-[60px] rounded-full border border-sky-400/55 opendive-listen-wave" />
            <span
              style={{ animationDelay: "800ms" }}
              className="pointer-events-none absolute w-[60px] h-[60px] rounded-full border border-cyan-300/40 opendive-listen-wave"
            />
          </>
        )}

        {/* Subtle sonar ripples while thinking/executing or speaking TTS */}
        {!listening && (speaking || isWorking) && (
          <>
            <span
              className={`pointer-events-none absolute w-[58px] h-[58px] rounded-full border opendive-sound-ring ${
                speaking ? "border-sky-300/60" : "border-white/35"
              }`}
            />
            <span
              style={{ animationDelay: "720ms" }}
              className={`pointer-events-none absolute w-[58px] h-[58px] rounded-full border opendive-sound-ring ${
                speaking ? "border-blue-400/45" : "border-white/25"
              }`}
            />
          </>
        )}

        {version.includes("-") && (
          <span data-testid="test-version" className="absolute bottom-1 pointer-events-none rounded-full bg-slate-950 px-2 py-0.5 text-[10px] font-semibold text-teal-200 ring-1 ring-teal-300/40">
            TEST {version}
          </span>
        )}
        {/* Main 58x58 Dots Orb */}
        <div
          role="button"
          tabIndex={0}
          title={`OpenDive ${version} · ${t.orbTooltip}`}
          onPointerDown={handleOrbPointerDown}
          onPointerMove={handleOrbPointerMove}
          onPointerUp={handleOrbPointerUp}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              toggleVoice();
            }
          }}
          onClick={(e) => {
            if (e.shiftKey) {
              cancelVoice();
              stopSpeaking();
              setTyping(true);
            }
          }}
          onContextMenu={(e) => {
            e.preventDefault();
            if (isTauriRuntime()) {
              void invokeCmd("open_settings_window").catch(() => {});
            }
          }}
          className={`relative w-[58px] h-[58px] rounded-full bg-[#131317]/92 backdrop-blur-2xl border flex items-center justify-center cursor-pointer transition-all duration-150 active:scale-95 ${accentBorder}`}
        >
          {/* Subtle rotating luminous rim while working */}
          {isWorking && !listening && (
            <span className="pointer-events-none absolute inset-[-2px] rounded-full border border-transparent border-t-sky-300/80 border-r-white/40 opendive-orb-spin" />
          )}

          {/* ALWAYS 4 Crisp Animated Circular Dots Inside Orb */}
          {listening ? (
            <div className="pointer-events-none flex items-center gap-[5px]">
              {bands.map((band, idx) => {
                const offsetY = Math.round(
                  -(band * 8 + (idx % 2 === 0 ? 1 : -1) * audioLevel * 2),
                );
                const dotScale = (0.95 + band * 0.52).toFixed(2);
                return (
                  <span
                    key={idx}
                    style={{
                      transform: `translate3d(0, ${offsetY}px, 0) scale(${dotScale})`,
                    }}
                    className="w-[5.5px] h-[5.5px] rounded-full bg-white shadow-[0_0_8px_rgba(125,211,252,0.85)] transition-transform duration-75"
                  />
                );
              })}
            </div>
          ) : speaking ? (
            <div className="pointer-events-none flex items-center gap-[5px]">
              {[0, 120, 240, 360].map((delay, idx) => (
                <span
                  key={idx}
                  style={{ animationDelay: `${delay}ms` }}
                  className="w-[5px] h-[5px] rounded-full bg-sky-200 opendive-dot-speak-orb"
                />
              ))}
            </div>
          ) : isWorking ? (
            <div className="pointer-events-none flex items-center gap-[5px]">
              {[0, 110, 220, 330].map((delay, idx) => (
                <span
                  key={idx}
                  style={{ animationDelay: `${delay}ms` }}
                  className="w-[5px] h-[5px] rounded-full bg-white opendive-dot-work"
                />
              ))}
            </div>
          ) : (
            <div className="pointer-events-none flex items-center gap-[4.5px]">
              {[0, 180, 360, 540].map((delay, idx) => (
                <span
                  key={idx}
                  style={{ animationDelay: `${delay}ms` }}
                  className="w-[4.5px] h-[4.5px] rounded-full bg-white/90 opendive-dot-breathe"
                />
              ))}
            </div>
          )}

          {/* Tucked crimson Stop chip during active autonomous run */}
          {active && (
            <button
              type="button"
              onPointerDown={(e) => e.stopPropagation()}
              onClick={(e) => {
                e.stopPropagation();
                void handleStop();
              }}
              aria-label={t.stop}
              title={t.stop}
              className="absolute -bottom-1 -right-1 w-[22px] h-[22px] rounded-full bg-[#e11d48] hover:bg-[#be123c] border border-[#131317] text-white flex items-center justify-center shadow-[0_2px_10px_rgba(225,29,72,0.55)] transition"
            >
              <Square className="w-2.5 h-2.5 fill-current" />
            </button>
          )}
        </div>
      </div>

      {typing && !confirmation && (
        <form
          className="flex gap-2 p-2 bg-zinc-900 rounded-xl"
          onSubmit={(e) => {
            e.preventDefault();
            if (typed.trim()) {
              void submitVoiceCommand(typed, "text");
              setTyping(false);
              setTyped("");
            }
          }}
        >
          <input
            autoFocus
            aria-label="Command"
            className="px-2"
            value={typed}
            onChange={(e) => setTyped(e.target.value)}
          />
          <button type="submit">↵</button>
          <button type="button" onClick={() => setTyping(false)}>
            ×
          </button>
        </form>
      )}
      {/* Directly Below-Orb Compact Confirmation Strip (only if user opted in) */}
      {confirmation && (
        <div className="w-[336px] mt-1 rounded-2xl bg-[#16161a]/95 border border-amber-400/35 backdrop-blur-2xl px-3 py-2 shadow-[0_12px_28px_rgba(0,0,0,0.6)] flex items-center justify-between gap-2 opendive-fade-in">
          <div className="min-w-0 flex-1 max-h-[186px] overflow-y-auto opendive-scroll break-words">
            <p className="text-[11px] font-medium text-amber-200">
              {confirmation.reasons.join(" ") || t.confirmTitle}
            </p>
            {confirmation.run_id === 0 && confirmation.overlay_text && (
              <p className="text-xs text-white/90 whitespace-pre-wrap break-words">
                {confirmation.overlay_text}
              </p>
            )}
            {confirmation.target_control && !hasActionPayload(confirmation.target_control) && (
              <p className="text-xs text-white/90">
                {t.targetControl}: <bdi>{confirmation.target_control}</bdi>
              </p>
            )}
            {confirmation.window_title && !hasActionPayload(confirmation.window_title) && (
              <p className="text-[10px] text-white/70">
                {t.targetWindow}: {confirmation.window_title}
              </p>
            )}
          </div>
          <div className="flex items-center gap-1.5 shrink-0">
            <button
              type="button"
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => void handleConfirm(false)}
              className="px-2.5 py-1 rounded-full bg-white/[0.08] hover:bg-white/[0.16] text-[11px] text-white/85 transition"
            >
              {t.cancel}
            </button>
            <button
              type="button"
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => void handleConfirm(true)}
              className="px-2.5 py-1 rounded-full bg-emerald-400 hover:bg-emerald-300 text-[#09120d] text-[11px] font-semibold transition"
            >
              {t.approve}
            </button>
          </div>
        </div>
      )}

      {/* Error Strip beneath orb */}
      {!typing && !confirmation && errorText && (
        <div className="w-[336px] mt-1 rounded-2xl bg-[#271217]/95 border border-rose-500/35 backdrop-blur-xl px-3 py-1.5 shadow-lg flex items-center justify-between gap-2 opendive-fade-in">
          <span className="text-[11px] text-rose-200 max-h-[84px] overflow-y-auto opendive-scroll">
            {errorText}
          </span>
          <button
            type="button"
            onClick={() => setErrorText(null)}
            className="text-rose-200/70 hover:text-white shrink-0"
          >
            <X className="w-3.5 h-3.5" />
          </button>
        </div>
      )}

      {/* Under-Orb Spoken/Written Reply or Live Listening/Status Caption */}
      {!typing && !confirmation && !errorText && bubbleText && (
        <div className="max-w-[404px] mt-1 rounded-2xl bg-[#151519]/92 border border-white/[0.13] backdrop-blur-2xl px-3.5 py-2 shadow-[0_12px_28px_rgba(0,0,0,0.55)] flex items-start gap-2 opendive-fade-in">
          {speaking && !active && !listening && (
            <Volume2 className="w-3.5 h-3.5 text-sky-300 shrink-0 mt-0.5 animate-pulse" />
          )}
          <p className="text-[12px] leading-snug text-white/92 max-h-[190px] overflow-y-auto opendive-scroll whitespace-pre-wrap break-words">
            {bubbleText}
          </p>
          {!active && !listening && !transcribing && (
            <button
              type="button"
              onClick={() => {
                stopSpeaking();
                setReplyText("");
              }}
              aria-label={t.close}
              className="text-white/40 hover:text-white shrink-0 mt-0.5"
            >
              <X className="w-3 h-3" />
            </button>
          )}
        </div>
      )}
    </div>
  );
}
