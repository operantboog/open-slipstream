// Slipstream — Native Desktop, Compact Command Bar / Voice Pill, Custom Model Picker & Live Agent Controller
(function () {
  "use strict";

  const MODELS = [
    {
      id: "local",
      name: "On this computer",
      shortLabel: "Local",
      cost: "Local compute",
      dotClass: "",
      summary: "Ollama, LM Studio, llama.cpp, vLLM, or MLX on loopback.",
      destination: "Local server"
    },
    {
      id: "remote",
      name: "My remote server",
      shortLabel: "Remote server",
      cost: "Server costs",
      dotClass: "cloud",
      summary: "Send main model requests to a server you configure.",
      destination: "Configured server"
    },
    {
      id: "subscription",
      name: "ChatGPT via Codex",
      shortLabel: "ChatGPT via Codex",
      cost: "Subscription",
      dotClass: "cloud",
      summary: "Send commands and screenshots to ChatGPT through Codex on this computer.",
      destination: "ChatGPT through Codex"
    },
    {
      id: "cloud",
      name: "Live cloud API",
      shortLabel: "API key",
      cost: "Usage-based",
      dotClass: "live",
      summary: "OpenAI, Anthropic, Gemini, OpenRouter, or a compatible API.",
      destination: "API provider"
    }
  ];

  const LOCAL_RUNTIME_PRESETS = [
    { label: "Auto-detect", url: "" },
    { label: "Ollama", url: "http://127.0.0.1:11434" },
    { label: "LM Studio", url: "http://127.0.0.1:1234/v1" },
    { label: "llama.cpp", url: "http://127.0.0.1:8080/v1" },
    { label: "vLLM / MLX", url: "http://127.0.0.1:8000/v1" }
  ];

  const CUSTOM_API_PRESETS = [
    { label: "OpenRouter", url: "https://openrouter.ai/api/v1" },
    { label: "Groq", url: "https://api.groq.com/openai/v1" },
    { label: "Together", url: "https://api.together.xyz/v1" },
    { label: "Fireworks", url: "https://api.fireworks.ai/inference/v1" },
    { label: "DeepSeek", url: "https://api.deepseek.com/v1" },
    { label: "xAI", url: "https://api.x.ai/v1" }
  ];

  const DECISION_API_PRESETS = [
    { label: "OpenAI", url: "https://api.openai.com/v1", model: "gpt-6-luna", dialect: "openai_chat" },
    { label: "OpenRouter", url: "https://openrouter.ai/api/v1", model: "typesafe/jev-1.14", dialect: "decisions" },
    { label: "Groq", url: "https://api.groq.com/openai/v1", model: "llama-3.1-8b-instant", dialect: "openai_chat" },
    { label: "Self-hosted", url: "http://127.0.0.1:8000/v1", model: "openjev-1.1", dialect: "systemone" }
  ];

  const DECISION_DIALECTS = [
    { id: "openai_chat", label: "OpenAI Chat" },
    { id: "decisions", label: "Decisions" },
    { id: "systemone", label: "SystemOne" }
  ];

  const CURATED_PROVIDER_MODELS = {
    openai: [
      { id: "gpt-6.1-terra", label: "GPT-6.1 Terra" },
      { id: "gpt-6.3-astra", label: "GPT-6.3 Astra" },
      { id: "gpt-6.2-sol", label: "GPT-6.2 Sol" },
      { id: "gpt-6-luna", label: "GPT-6 Luna" }
    ],
    anthropic: [
      { id: "claude-sonnet-5.5", label: "Claude Sonnet 5.5" },
      { id: "claude-opus-5.5", label: "Claude Opus 5.5" },
      { id: "claude-haiku-5.5", label: "Claude Haiku 5.5" }
    ],
    gemini: [
      { id: "gemini-4-neon", label: "Gemini 4 Neon" },
      { id: "gemini-4-hydrogen", label: "Gemini 4 Hydrogen" },
      { id: "gemini-4-carbon", label: "Gemini 4 Carbon" },
      { id: "gemini-3.5-flash-lite", label: "Gemini 3.5 Flash-Lite" }
    ],
    custom: [
      { id: "qwen3-vl-8b", label: "Qwen3-VL 8B" },
      { id: "gpt-6.1-terra", label: "GPT-6.1 Terra" }
    ],
    remote: [
      { id: "muse-glimmer-1.5-30b", label: "Muse Glimmer 1.5 30B" },
      { id: "qwen3-vl-8b", label: "Qwen3-VL 8B" },
      { id: "groundgui-8b", label: "GroundGUI 8B" },
      { id: "openjev-1.1", label: "OpenJev 1.1" }
    ],
    local: []
  };

  const PROVIDER_DEFAULTS = {
    openai: { label: "OpenAI", model: "gpt-6.1-terra", placeholder: "sk-proj-..." },
    anthropic: { label: "Anthropic", model: "claude-sonnet-5-5", placeholder: "sk-ant-..." },
    gemini: { label: "Gemini", model: "gemini-4-neon", placeholder: "AIza..." },
    custom: { label: "Custom", model: "qwen3-vl-8b", placeholder: "Bearer / API key..." }
  };

  const MODE_LABELS = {
    background: "Background",
    drive: "Cursor",
    guide: "Preview"
  };

  const MODE_PICKER_LABELS = {
    background: "In background",
    drive: "Move cursor",
    guide: "Preview first"
  };

  const urlParams = new URLSearchParams(window.location.search);
  const isNativeHost =
    urlParams.get("native") === "1" ||
    Boolean(window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.slipstreamWindow);
  if (isNativeHost) {
    document.documentElement.setAttribute("data-native", "1");
  }

  const state = {
    windowMode: ["bar", "pill"].includes(urlParams.get("mode")) ? urlParams.get("mode") : "full",
    barHasToast: false,
    barHeight: 56,
    lastBarAnswerText: "",
    running: false,
    view: "home",
    theme: "light",
    modelId: "local",
    mode: localStorage.getItem("slipstream_mode") || "drive",
    target: localStorage.getItem("slipstream_target") || "Whole screen",
    openApps: ["Whole screen", "Current window"],
    windowRequest: null,
    speech: null,
    stopRequests: 0,
    askBeforeSensitive: true,
    lastConnections: new Map(),
    connectionWrites: new Map(),
    settingsTail: Promise.resolve(),
    settingsRevision: 0,
    settingsGeneration: 0,
    modelWrites: 0,
    modelConfirmed: false,
    catalogRequests: new Map(),
    pendingConfirm: null,
    selectedRow: 0,
    keyboardNavActive: false,
    paletteIndex: 0,
    frecency: { "go-home": 4, "compact-bar": 3, "go-models": 3 },
    lastEscAt: null,
    showCustomModelInput: false,
    editingApiKeyProvider: null,
    editingSystem1Key: false,
    connTest: { pending: false, envelope: null, ok: null, message: "", hint: "" },
    decisionTest: { pending: false, ok: null, message: "", hint: "" },
    catalogByProvider: Object.assign({}, CURATED_PROVIDER_MODELS),
    history: [],
    thread: [],
    liveExec: null,
    livePollTimer: null,
    livePollToken: null,
    liveTickTimer: null,
    liveStartedAt: null,
    activeMission: null,
    dismissedMissionId: null,
    missionPollTimer: null,
    auth: {
      settings_revision: null,
      selected_envelope: "local",
      active_provider: "openai",
      active_model: "gpt-6.1-terra",
      provider_models: {},
      custom_base_url: "",
      saved_keys: {},
      remote_server_url: "http://your-gpu-host:8000/v1",
      remote_model: "qwen3-vl-8b",
      remote_token_hint: null,
      local_server_url: "",
      local_model: "",
      codex_cli_available: false,
      codex_selected: false,
      claude_cli_available: false,
      claude_mcp_command: "slipstream mcp",
      accessibility_granted: false,
      screen_capture_granted: false,
      system1_enabled: true,
      system1_ready: false,
      system1_weights_installed: false,
      system1_status_summary: "Decision model status unavailable.",
      system1_mode: "local",
      system1_dialect: "openai_chat",
      system1_base_url: "",
      system1_model: "",
      system1_key_hint: null,
      system1_local_model_path: "",
      realtime_gpu_enabled: false,
      realtime_gpu_protocol: "openai_stream",
      realtime_gpu_url: "",
      realtime_gpu_model: "",
      realtime_gpu_key_hint: null,
      realtime_gpu_fallback_to_primary: true,
      realtime_gpu_configured: false
    },
    realtimeGpuTest: { pending: false, ok: null, message: "", hint: "" },
    realtimeGpuExpanded: false,
    editingRealtimeGpuKey: false,
    diagnostics: []
  };

  const $ = (id) => document.getElementById(id);

  function escapeHtml(s) {
    return String(s).replace(/[&<>"']/g, (c) => (
      { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]
    ));
  }

  function notifyNativeHost(windowMode, hasToast = state.barHasToast, barHeight = state.barHeight) {
    try {
      if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.slipstreamWindow) {
        window.webkit.messageHandlers.slipstreamWindow.postMessage({
          mode: windowMode,
          hasToast: Boolean(hasToast),
          barHeight: Number(barHeight) || 56
        });
      } else if (window.__TAURI__ && window.__TAURI__.core) {
        window.__TAURI__.core.invoke("set_window_mode", {
          mode: windowMode,
          hasToast: Boolean(hasToast),
          barHeight: Number(barHeight) || 56
        });
      }
    } catch (_) {
      // Standalone view
    }
  }

  function postNativeWindowAction(action) {
    try {
      if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.slipstreamWindow) {
        window.webkit.messageHandlers.slipstreamWindow.postMessage({ action });
        return true;
      } else if (
        action === "beginDrag" &&
        window.__TAURI__ &&
        window.__TAURI__.window &&
        typeof window.__TAURI__.window.getCurrentWindow === "function"
      ) {
        window.__TAURI__.window.getCurrentWindow().startDragging();
        return true;
      }
    } catch (_) {
      // Standalone browser preview
    }
    return false;
  }

  function wireFloatingWindowDrag() {
    const isInteractiveNoDrag = (el) => {
      if (!el || typeof el.closest !== "function") return false;
      if (el.closest(".compact-drag-grip") || el.closest(".compact-mark")) return false;
      return Boolean(
        el.closest("input, textarea, select, button, a, label, .bar-toast-body, .bar-toast-footer, [data-no-drag]")
      );
    };

    ["compact-bar-shell", "compact-pill-shell"].forEach((shellId) => {
      const shell = $(shellId);
      if (!shell) return;
      shell.addEventListener("mousedown", (e) => {
        if (e.button !== 0) return;
        if (isInteractiveNoDrag(e.target)) return;
        e.preventDefault();
        postNativeWindowAction("beginDrag");
      });
    });

    ["bar-drag-grip", "pill-drag-grip"].forEach((gripId) => {
      const grip = $(gripId);
      if (!grip) return;
      grip.addEventListener("dblclick", (e) => {
        e.preventDefault();
        e.stopPropagation();
        postNativeWindowAction("resetPosition");
      });
    });

    // Allow dragging the Voice Pill directly from its status label if moved > 4px,
    // while preserving normal click-to-toggle when clicked in place!
    const pillMicBtn = $("pill-mic-btn");
    if (pillMicBtn) {
      let downPt = null;
      let dragged = false;
      const onMove = (ev) => {
        if (!downPt || dragged) return;
        const dist = Math.hypot(ev.screenX - downPt.x, ev.screenY - downPt.y);
        if (dist >= 4) {
          dragged = true;
          postNativeWindowAction("beginDrag");
        }
      };
      const onUp = () => {
        downPt = null;
        window.removeEventListener("mousemove", onMove);
        window.removeEventListener("mouseup", onUp);
      };
      pillMicBtn.addEventListener("mousedown", (e) => {
        if (e.button !== 0) return;
        downPt = { x: e.screenX, y: e.screenY };
        dragged = false;
        window.addEventListener("mousemove", onMove);
        window.addEventListener("mouseup", onUp);
      });
      pillMicBtn.addEventListener(
        "click",
        (e) => {
          if (dragged) {
            e.preventDefault();
            e.stopImmediatePropagation();
            dragged = false;
          }
        },
        true
      );
    }
  }

  // A conversation may be cleared without dismissing unrelated stop warnings.
  let barOwner = null;
  function barHasControls() {
    return barOwner === "live" || barOwner === "controls";
  }

  function dismissBarNotice() {
    if (!state.barHasToast || (state.running && barHasControls()) ||
        (barOwner === "controls" && hasActiveMission())) return;
    setBarToast(null);
  }

  function showCommandNotice(message) {
    if (state.windowMode !== "bar") showNotice(message);
    else if (hasActiveMission()) renderMissionUi(message);
    else setBarToast(message);
  }

  function showBarMessage(owner, ...args) {
    setBarToast(...args);
    barOwner = owner;
  }

  function setBarToast(
    text,
    actionLabel,
    onAction,
    metaLabel = "",
    secondaryLabel = null,
    onSecondary = null,
    headingLabel = ""
  ) {
    barOwner = null;
    const box = $("bar-toast");
    const headingEl = $("bar-toast-heading");
    const act = $("bar-toast-action");
    const sec = $("bar-toast-secondary");
    const copyBtn = $("bar-toast-copy");
    const closeBtn = $("bar-toast-close");
    const metaEl = $("bar-toast-meta");

    if (!text) {
      state.barHasToast = false;
      state.barHeight = 56;
      state.lastBarAnswerText = "";
      box.classList.add("hidden");
      box.classList.remove("expanded-answer");
      $("bar-toast-text").textContent = "";
      if (metaEl) metaEl.textContent = "";
      act.textContent = "";
      act.classList.add("hidden");
      act.onclick = null;
      if (headingEl) {
        headingEl.textContent = "";
        headingEl.classList.add("hidden");
      }
      if (sec) {
        sec.textContent = "";
        sec.classList.add("hidden");
        sec.onclick = null;
      }
      if (state.windowMode === "bar") notifyNativeHost("bar", false, 56);
      return;
    }

    const rawText = String(text);
    const hasHeading = Boolean(headingLabel && String(headingLabel).trim());
    const hasCustomControls = Boolean((actionLabel && onAction) || (secondaryLabel && onSecondary));
    // Action buttons can leave too little room for even a short explanation.
    const expanded = hasHeading || hasCustomControls || rawText.length > 68 || rawText.includes("\n");
    state.barHasToast = true;
    state.lastBarAnswerText = rawText;

    if (headingEl) {
      headingEl.textContent = hasHeading ? String(headingLabel).trim() : "";
      headingEl.classList.toggle("hidden", !hasHeading);
    }
    $("bar-toast-text").textContent = rawText;
    box.classList.toggle("expanded-answer", expanded);
    if (metaEl) {
      metaEl.textContent = metaLabel || "";
    }

    if (actionLabel && onAction) {
      act.textContent = actionLabel;
      act.classList.remove("hidden");
      act.onclick = onAction;
    } else {
      act.textContent = "";
      act.classList.add("hidden");
      act.onclick = null;
    }

    if (sec) {
      if (secondaryLabel && onSecondary) {
        sec.textContent = secondaryLabel;
        sec.classList.remove("hidden");
        sec.onclick = onSecondary;
      } else {
        sec.textContent = "";
        sec.classList.add("hidden");
        sec.onclick = null;
      }
    }

    if (copyBtn) {
      copyBtn.classList.toggle("hidden", !expanded || hasCustomControls);
      copyBtn.textContent = "Copy";
    }
    if (closeBtn) {
      // A settings link can be dismissed. Live controls stay available until the task ends.
      closeBtn.classList.toggle("hidden", !expanded || (hasCustomControls && hasHeading));
    }

    box.classList.remove("hidden");

    // Measure actual card height so the floating native NSWindow expands cleanly without clipping
    const measuredToastH = expanded
      ? Math.min(324, Math.max(128, 56 + box.scrollHeight + 4))
      : 90;
    state.barHeight = measuredToastH;
    if (state.windowMode === "bar") {
      notifyNativeHost("bar", true, measuredToastH);
    }
  }

  function setWindowMode(nextMode) {
    if (nextMode !== "full") {
      if (state.pendingConfirm) return;
      closePalette();
    }
    const previous = state.windowMode;
    const cycling = state.windowRequest?.cycle;
    if (previous !== nextMode) {
      cancelWindowLookup();
      retireVoice();
    }
    state.windowMode = nextMode;
    if (previous === "bar" && nextMode !== "bar" && barHasControls()) {
      setBarToast(null);
    }
    document.documentElement.setAttribute("data-window-mode", nextMode);

    $("full-page-shell").classList.toggle("hidden", nextMode !== "full");
    $("mobile-tabs-nav").classList.toggle("hidden", nextMode !== "full");
    $("compact-bar-shell").classList.toggle("hidden", nextMode !== "bar");
    $("compact-pill-shell").classList.toggle("hidden", nextMode !== "pill");

    $("win-full-btn").classList.toggle("active", nextMode === "full");
    $("win-full-btn").setAttribute("aria-pressed", String(nextMode === "full"));
    $("win-bar-btn").classList.toggle("active", nextMode === "bar");
    $("win-bar-btn").setAttribute("aria-pressed", String(nextMode === "bar"));
    $("win-pill-btn").classList.toggle("active", nextMode === "pill");
    $("win-pill-btn").setAttribute("aria-pressed", String(nextMode === "pill"));

    if (previous !== "full" && nextMode === "full") {
      renderActivity();
      updateLiveClock(state.livePollToken);
    }
    if (previous === "full" && nextMode !== "full") $("activity-list").replaceChildren();
    if (previous !== nextMode && nextMode === "pill" && !cycling && !pillCanStop()) startVoice();
    if (state.windowMode !== nextMode) return;
    if (previous !== "bar" && nextMode === "bar" &&
        ((state.running && state.liveExec) || !state.barHasToast || barOwner === "thread")) {
      if (state.running && state.liveExec) renderLiveRunUi();
      else if (hasActiveMission()) renderMissionUi();
      else if (state.lastStopReleaseNotice && !$("notice-bar").classList.contains("hidden") &&
               $("notice-text").textContent === state.lastStopReleaseNotice.message) {
        setBarToast(state.lastStopReleaseNotice.message);
      }
    }
    syncPillStatus();
    notifyNativeHost(nextMode, state.barHasToast);

    if (nextMode === "bar") {
      setTimeout(() => $("bar-input").focus(), 20);
    } else if (nextMode === "full" && state.view === "home") {
      setTimeout(() => $("composer-input").focus(), 20);
    }
  }

  window.slipstreamSetWindowMode = setWindowMode;

  function pillCanStop() {
    return state.running || (hasActiveMission() && state.activeMission.status === "running");
  }

  function syncPillStatus() {
    const button = $("pill-mic-btn");
    const phase = state.speech?.phase;
    const busy = pillCanStop();
    const dot = $("pill-dot");
    dot.classList.toggle("active", phase === "listening" || !!busy);
    dot.classList.toggle("stoppable", !!busy);
    const seconds = state.liveStartedAt !== null && state.running ? " · " + liveElapsedLabel() : "";
    const label = state.stopRequests ? "Stopping…" :
      busy ? "Stop" + seconds :
      phase === "starting" ? "Starting voice…" :
      phase === "finishing" ? "Finishing…" :
      (phase === "listening" ? "Listening · " : "Tap to talk · ") + state.target;
    $("pill-status-text").textContent = label;
    button.title = state.stopRequests ? "Stopping…" :
      busy ? "Stop and release input" :
      phase === "listening" ? "Finish voice input for " + state.target :
      phase ? "Cancel voice input" : "Start voice input for " + state.target;
    button.setAttribute("aria-label", button.title);
  }

  function populateCommand(text) {
    noteDraftEdit();
    if (state.windowMode === "pill") setWindowMode("bar");
    if (state.windowMode === "bar") {
      $("bar-input").value = text;
      $("bar-input").focus();
    } else {
      switchView("home");
      $("composer-input").value = text;
      $("composer-input").focus();
    }
  }

  const COMMANDS = [
    { id: "compact-bar", label: "Compress to Floating Typing Bar", shortcut: "⌘\\", run: () => setWindowMode("bar") },
    { id: "compact-pill", label: "Compress to Floating Voice Pill", shortcut: "⇧⌘\\", run: () => setWindowMode("pill") },
    { id: "expand-full", label: "Expand Full Window", shortcut: "", run: () => setWindowMode("full") },
    { id: "go-home", label: "Go to Home", shortcut: "⌘1", run: () => { setWindowMode("full"); switchView("home"); } },
    { id: "go-models", label: "Models, Sign-In & API Keys", shortcut: "⌘2", run: () => { setWindowMode("full"); switchView("models"); } },
    { id: "go-settings", label: "Open Settings", shortcut: "⌘3", run: () => { setWindowMode("full"); switchView("settings"); } },
    { id: "toggle-voice", label: "Toggle Voice Input", shortcut: "⌘D", run: () => toggleVoice() },
    { id: "use-local", label: "Use Local Main Model", shortcut: "⇧⌘A", run: () => selectEnvelope("local") },
    { id: "use-cloud", label: "Use Saved Cloud API Key", shortcut: "", run: () => selectEnvelope("cloud") },
    { id: "toggle-s1", label: "Toggle Decision Model", shortcut: "", run: () => toggleSystemOne() },
    { id: "toggle-theme", label: "Switch Light / Dark Appearance", shortcut: "⇧⌘L", run: () => setTheme(state.theme === "light" ? "dark" : "light") },
    { id: "ex-screen", label: "Example: What apps are open on my screen?", shortcut: "", run: () => populateCommand("What apps are open on my screen?") },
    { id: "ex-tab", label: "Example: Open a new tab in Safari", shortcut: "", run: () => populateCommand("Open a new tab in Safari") },
    { id: "stop-now", label: "Stop & Release All Keys", shortcut: "Esc×2", run: () => emergencyStop() }
  ];

  function currentModel() {
    return MODELS.find((m) => m.id === state.modelId) || MODELS[0];
  }

  function selectableTargets() {
    return state.mode === "background"
      ? state.openApps.filter(app => app !== "Whole screen")
      : state.openApps;
  }

  function renderTargetMenu() {
    const menu = $("target-menu");
    menu.innerHTML = selectableTargets()
      .map(
        (app) => `<button type="button" class="picker-option ${app === state.target ? "selected" : ""}" role="option" aria-selected="${app === state.target}" data-value="${escapeHtml(app)}">${escapeHtml(app)}</button>`
      )
      .join("");
    menu.querySelectorAll(".picker-option").forEach((opt) => {
      opt.addEventListener("click", (e) => {
        e.stopPropagation();
        setTarget(opt.dataset.value);
        closeAllPickers();
      });
    });
  }

  // The picker can move to the next command while Stop still owns the submitted one.
  function syncBarScope() {
    const button = $("bar-target-btn");
    const active = state.running && state.liveExec?.target;
    const next = !!active && active !== state.target;
    const label = next
      ? `Next · ${state.target}. Running on ${active}. Change next target.`
      : `Cycle desktop scope · ${state.target}`;
    button.toggleAttribute("data-next", next);
    if (next) button.setAttribute("aria-label", label);
    else button.removeAttribute("aria-label");
    button.title = state.windowRequest?.cycle ? `Finding apps… ${label}` : label;
  }

  function cancelWindowLookup(unchanged = false) {
    const request = state.windowRequest;
    if (!request) return;
    state.windowRequest = null;
    clearTimeout(request.timer);
    request.controller.abort();
    if (request.menu) $("target-btn").removeAttribute("aria-busy");
    if (!request.cycle) return;
    $("bar-target-btn").removeAttribute("aria-busy");
    syncBarScope();
    syncCommandButtons();
    if (unchanged && !state.barHasToast && !state.running && !hasActiveMission() &&
        state.windowMode === "bar" && !state.stopRequests) {
      showBarMessage("target", "Target unchanged. Expand to choose an app.");
    }
  }

  function noteDraftEdit() {
    // Even an undone edit invalidates a pending scope change. Keep Run
    // blocked until the reply or timeout so Enter cannot reach the old app.
    if (state.windowRequest?.cycle) state.windowRequest.edited = true;
  }

  async function refreshOpenDesktopWindows(purpose = "startup") {
    cancelWindowLookup();
    const cycle = purpose === "cycle", menu = purpose === "menu";
    const request = { cycle, menu, controller: new AbortController() };
    state.windowRequest = request;
    // Cover body decoding as well as the initial fetch. A late reply or
    // timer from an older lookup must never change a newer selection.
    request.timer = setTimeout(() => {
      if (state.windowRequest === request) cancelWindowLookup(true);
    }, 3000);
    if (menu) $("target-btn").setAttribute("aria-busy", "true");
    if (cycle) {
      retireVoice();
      $("bar-target-btn").setAttribute("aria-busy", "true");
      syncBarScope();
      syncCommandButtons();
    }
    try {
      const resp = await fetch("/api/system/windows", { signal: request.controller.signal });
      if (!resp.ok || state.windowRequest !== request) return;
      const data = await resp.json();
      if (state.windowRequest !== request || request.edited || !Array.isArray(data?.apps)) return;
      if (cycle && data.apps.some(app => typeof app !== "string" || !app.trim())) return;
      const merged = ["Whole screen", "Current window"];
      for (const app of data.apps) {
        if (typeof app === "string" && app && !merged.includes(app)) merged.push(app);
      }
      state.openApps = merged.slice(0, 12);
      if (cycle) {
        // A failed native read can arrive as an empty list. A disappearing
        // app must not cycle a named target into Whole screen.
        const targets = selectableTargets();
        const current = targets.indexOf(state.target);
        if (merged.length === 2 || current === -1) return;
        setTarget(targets[(current + 1) % targets.length]);
      } else {
        renderTargetMenu();
        if (menu) {
          $("target-menu").classList.remove("hidden");
          $("target-btn").setAttribute("aria-expanded", "true");
        }
      }
    } catch (_) {
      // Keep the displayed scope. Never cycle through an old list on failure.
    } finally {
      // A successful cycle has already committed and retired this request.
      if (state.windowRequest === request) cancelWindowLookup(true);
    }
  }

  function setTarget(target) {
    if (target === "Whole screen" && state.mode === "background") return;
    cancelWindowLookup();
    if (barOwner === "target") setBarToast(null);
    if (target !== state.target) retireVoice();
    state.target = target;
    try { localStorage.setItem("slipstream_target", target); } catch (_) {}
    $("target-label").textContent = target;
    $("bar-target-btn").textContent = target;
    syncBarScope();
    renderTargetMenu();
    syncPillStatus();
  }

  // Show the submitted scope. An app name in the prompt may be quoted text.
  function parseSensitiveConfirm(prompt, target) {
    // Wording only. One quoted Type/Write payload may mention a sensitive
    // action. Keep the specific warning for mixed or incomplete instructions.
    if (/^ *(?:type|write) +(?:"[^"]+"|'[^']+'|“[^”]+”|‘[^’]+’) *$/i.test(prompt) &&
        !/[\u0000-\u001f\u007f-\u009f\u2028\u2029]/.test(prompt)) {
      return {
        heading: "Review sensitive text",
        subject: prompt,
        destination: `${target} · This Mac`,
        buttonLabel: "Continue",
        prompt
      };
    }
    const lower = prompt.toLowerCase();
    if (lower.includes("delete") || lower.includes("remove") || lower.includes("trash")) {
      const cleaned = prompt
        .replace(/^(delete|remove|trash)\s+/i, "")
        .replace(/\s+in\s+[a-z0-9 ._-]+$/i, "")
        .trim();
      return {
        heading: "Delete file",
        subject: cleaned || prompt,
        destination: `${target} · This Mac`,
        buttonLabel: "Delete file",
        prompt
      };
    }
    if (lower.includes("send")) {
      return {
        heading: "Send message",
        subject: prompt,
        destination: `${target} · This Mac`,
        buttonLabel: "Send",
        prompt
      };
    }
    return {
      heading: "Confirm payment",
      subject: prompt,
      destination: `${target} · This Mac`,
      buttonLabel: "Confirm payment",
      prompt
    };
  }

  function switchView(view) {
    if (state.view !== view) {
      cancelWindowLookup();
      retireVoice();
    }
    state.view = view;
    ["home", "models", "settings"].forEach((v) => {
      $(`view-${v}`).classList.toggle("hidden", v !== view);
    });
    document.querySelectorAll(".nav-link, .mobile-tab").forEach((btn) => {
      const active = btn.dataset.view === view;
      btn.classList.toggle("active", active);
      if (active) {
        btn.setAttribute("aria-current", "page");
      } else {
        btn.removeAttribute("aria-current");
      }
    });
    if (view === "models") fetchSelectedCatalog();
    if (view === "settings") refreshGuardStatus();
  }

  function setTheme(theme) {
    state.theme = theme;
    document.documentElement.setAttribute("data-theme", theme);
    const meta = document.querySelector('meta[name="theme-color"]');
    if (meta) meta.setAttribute("content", theme === "dark" ? "#141416" : "#FAF9F6");
    $("theme-light-btn").classList.toggle("active", theme === "light");
    $("theme-light-btn").setAttribute("aria-pressed", String(theme === "light"));
    $("theme-dark-btn").classList.toggle("active", theme === "dark");
    $("theme-dark-btn").setAttribute("aria-pressed", String(theme === "dark"));
  }

  function setMode(mode) {
    if (state.mode !== mode) {
      cancelWindowLookup();
      retireVoice();
    }
    state.mode = mode;
    try { localStorage.setItem("slipstream_mode", mode); } catch (_) {}
    $("mode-label").textContent = MODE_PICKER_LABELS[mode] || "In background";
    document.querySelectorAll("#mode-menu .picker-option").forEach((opt) => {
      const sel = opt.dataset.value === mode;
      opt.classList.toggle("selected", sel);
      opt.setAttribute("aria-selected", String(sel));
    });
    document.querySelectorAll("[data-settings-mode]").forEach((btn) => {
      const active = btn.dataset.settingsMode === mode;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-pressed", String(active));
    });
    const modeDesc = $("settings-mode-desc");
    if (modeDesc) {
      const MODE_DESCRIPTIONS = {
        background: "Acts inside the target window without moving your mouse.",
        drive: "Moves the pointer and clicks directly on screen.",
        guide: "Draws visual highlights first without clicking."
      };
      modeDesc.textContent = MODE_DESCRIPTIONS[mode] || MODE_DESCRIPTIONS.drive;
    }
    if (mode === "background" && state.target === "Whole screen") {
      setTarget("Current window");
    } else {
      renderTargetMenu();
    }
  }

  function closeAllPickers() {
    if (state.windowRequest?.menu) cancelWindowLookup();
    ["target", "mode"].forEach((k) => {
      const m = $(`${k}-menu`);
      const b = $(`${k}-btn`);
      if (m) m.classList.add("hidden");
      if (b) b.setAttribute("aria-expanded", "false");
    });
    document.querySelectorAll(".model-picker-menu").forEach((el) => el.classList.add("hidden"));
    document.querySelectorAll(".model-picker-btn").forEach((el) => el.setAttribute("aria-expanded", "false"));
  }

  function updateTopStatusBadge() {
    const m = currentModel();
    let label = m.shortLabel;
    let dot = m.dotClass;
    if (m.id === "local" && state.auth.system1_enabled &&
        state.auth.system1_mode?.toLowerCase() === "api" &&
        state.auth.system1_base_url?.trim() && state.auth.system1_model?.trim()) {
      label = "Local + Decision API";
      dot = "cloud";
    } else if (m.id === "subscription") {
      label = state.auth.codex_selected && state.auth.codex_cli_available
        ? "ChatGPT via Codex" : "Set up Codex";
    } else if (m.id === "cloud") {
      const prov = PROVIDER_DEFAULTS[state.auth.active_provider] || PROVIDER_DEFAULTS.openai;
      const hasKey = Boolean(state.auth.saved_keys && state.auth.saved_keys[state.auth.active_provider]);
      label = hasKey ? `${prov.label} · ${state.auth.active_model}` : `${prov.label} (add key)`;
    } else if (m.id === "remote") {
      label = `Remote · ${state.auth.remote_model || "qwen3-vl-8b"}`;
    }
    $("status-label").textContent = state.modelWrites ? "Saving…" :
      state.modelConfirmed ? label : "Check model";
    $("status-dot").className = `status-dot ${dot}`.trim();

    renderPermissionControls();
    renderGuardControls();
    renderDecisionModelCard();
    renderRealtimeGpuCard();
    renderRealtimeGpuSwitchPills();
  }

  function renderGuardControls() {
    const g = state.auth && state.auth.guards;
    if (!g) return;
    state.askBeforeSensitive = g.ask_before_irreversible !== false;
    const safetyBtn = $("safety-toggle-btn");
    if (safetyBtn) {
      safetyBtn.classList.toggle("on", state.askBeforeSensitive);
      safetyBtn.setAttribute("aria-checked", String(state.askBeforeSensitive));
    }
    const idleBtn = $("idle-toggle-btn");
    if (idleBtn) {
      const idleOn = Boolean(g.idle_auto_pause_enabled && g.idle_auto_pause_secs > 0);
      idleBtn.classList.toggle("on", idleOn);
      idleBtn.setAttribute("aria-checked", String(idleOn));
    }
    const idleDesc = $("settings-idle-desc");
    if (idleDesc) {
      const secs = Number(g.idle_auto_pause_secs || 25);
      idleDesc.textContent = g.idle_auto_pause_enabled && secs > 0
        ? `Pauses interactive cloud sessions after ${secs} seconds without activity.`
        : "Idle auto-pause is off.";
    }
    const capInput = $("budget-cap-input");
    if (capInput && document.activeElement !== capInput) {
      capInput.value = Number(g.session_budget_cap_usd ?? 2).toFixed(2);
    }
    const desc = $("settings-budget-desc");
    if (desc) {
      const spent = Number(g.session_spent_usd || 0).toFixed(2);
      const cap = Number(g.session_budget_cap_usd || 0).toFixed(2);
      const tokens = Number(g.session_input_tokens || 0) + Number(g.session_output_tokens || 0);
      if (!g.budget_guard_enabled || Number(g.session_budget_cap_usd || 0) <= 0) {
        desc.textContent = `$${spent} estimated cloud spend · ${tokens.toLocaleString()} tokens · Cap disabled.`;
      } else if (g.budget_gate_status === "hard_cap_reached") {
        desc.textContent = `Cap reached ($${spent} of $${cap}) · Raise the cap or reset to resume cloud calls.`;
      } else if (g.budget_gate_status === "paused_50_percent") {
        desc.textContent = `50% checkpoint ($${spent} of $${cap}) · Choose Continue to allow the remaining half.`;
      } else {
        desc.textContent = `$${spent} of $${cap} estimated cloud spend · ${tokens.toLocaleString()} tokens · Pauses at 50% and stops at cap.`;
      }
    }
    const ackBtn = $("budget-ack-btn");
    if (ackBtn) {
      ackBtn.classList.toggle("hidden", g.budget_gate_status !== "paused_50_percent");
    }
  }

  async function refreshGuardStatus() {
    try {
      const res = await fetch("/api/guards/status");
      const snap = await res.json().catch(() => null);
      if (res.ok && snap) {
        if (!state.auth) state.auth = {};
        state.auth.guards = snap;
        renderGuardControls();
      }
    } catch (_) {}
  }

  let lastActivityPingAt = 0;
  function pingGuardActivity() {
    const now = Date.now();
    if (now - lastActivityPingAt < 10000) return;
    lastActivityPingAt = now;
    fetch("/api/guards/activity", { method: "POST" }).catch(() => {});
  }

  async function saveGuardSettings(patch) {
    const previous = state.settingsTail;
    let done;
    state.settingsTail = new Promise((resolve) => { done = resolve; });
    await previous;
    try {
      const res = await fetch("/api/guards/settings", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          settings_revision: state.auth.settings_revision || null,
          ...patch
        })
      });
      const data = await res.json().catch(() => ({}));
      if (res.ok && data && data.guards) {
        state.auth = data;
        renderGuardControls();
        showNotice("Safety limits saved.");
        return true;
      } else {
        renderGuardControls();
        if (data && data.error) showNotice(data.error);
        return false;
      }
    } catch (_) {
      renderGuardControls();
      showNotice("Could not save safety limits.");
      return false;
    } finally {
      done();
    }
  }

  async function acknowledgeBudgetCheckpoint() {
    try {
      const res = await fetch("/api/guards/acknowledge-budget", { method: "POST" });
      const snap = await res.json().catch(() => null);
      if (res.ok && snap) {
        state.auth.guards = snap;
        renderGuardControls();
        showNotice("50% spending checkpoint acknowledged.");
      }
    } catch (_) {}
  }

  async function resetSessionSpend() {
    try {
      const res = await fetch("/api/guards/reset-spend", { method: "POST" });
      const snap = await res.json().catch(() => null);
      if (res.ok && snap) {
        state.auth.guards = snap;
        renderGuardControls();
        showNotice("Session spend counter reset to $0.00.");
      }
    } catch (_) {}
  }

  function renderPermissionControls() {
    const srCtrl = $("screen-perm-control");
    if (srCtrl) {
      if (state.auth.screen_capture_granted) {
        srCtrl.innerHTML = `<span class="perm-granted-badge">✓ Granted</span>`;
      } else {
        srCtrl.innerHTML = `<button type="button" id="open-screen-perm-btn" class="ghost-btn perm-action-btn">Grant access</button>`;
        $("open-screen-perm-btn").addEventListener("click", () => openMacPrivacyPane("screen"));
      }
    }
    const axCtrl = $("ax-perm-control");
    if (axCtrl) {
      if (state.auth.accessibility_granted) {
        axCtrl.innerHTML = `<span class="perm-granted-badge">✓ Granted</span>`;
      } else {
        axCtrl.innerHTML = `<button type="button" id="open-ax-perm-btn" class="ghost-btn perm-action-btn">Grant access</button>`;
        $("open-ax-perm-btn").addEventListener("click", () => openMacPrivacyPane("accessibility"));
      }
    }
  }

  async function saveDecisionModelConfig(payload) {
    if (state.modelWrites) return false;
    state.decisionTest = { pending: false, ok: null, message: "", hint: "" };
    // The shared save already refreshes the card when it settles.
    return saveModelSetting("decision-model", payload);
  }

  function renderDecisionModelCard(draft = null) {
    const card = $("decision-model-card");
    if (!card) return;
    const a = state.auth;
    const enabled = a.system1_enabled !== false;
    const mode = (a.system1_mode || "local").toLowerCase() === "api" ? "api" : "local";
    const dialect = (a.system1_dialect || "openai_chat").toLowerCase();
    const t = state.decisionTest || {};

    let statusLine = a.system1_status_summary || "";
    if (!enabled) {
      statusLine = "Off — commands go straight to your main model.";
    } else if (!statusLine) {
      statusLine = mode === "api"
        ? "Routes quick checks and single-click actions through a fast decision API."
        : "Handles app checks, switching apps, and shortcuts locally before your main model.";
    }

    const testResultHtml = t.message
      ? `<div role="status" class="conn-test-result ${t.ok === true ? "ok" : t.ok === false ? "err" : ""}">
           <span>${escapeHtml(t.message)}</span>
           ${t.hint ? `<span class="conn-test-hint">${escapeHtml(t.hint)}</span>` : ""}
         </div>`
      : "";

    let bodyHtml = "";
    if (enabled) {
      const modeTabs = `
        <div class="provider-tabs decision-tabs-2" role="group" aria-label="Decision model runtime">
          <button type="button" class="prov-tab ${mode === "local" ? "active" : ""}" data-s1-mode="local" aria-pressed="${mode === "local"}">Local GGUF</button>
          <button type="button" class="prov-tab ${mode === "api" ? "active" : ""}" data-s1-mode="api" aria-pressed="${mode === "api"}">Decision API</button>
        </div>`;

      if (mode === "local") {
        bodyHtml = `
          <div class="decision-config" onclick="event.stopPropagation()">
            ${modeTabs}
            <div class="field-group">
              <label for="s1-local-path-input" class="field-label">Local GGUF model path (optional)</label>
              <div class="input-row">
                <input id="s1-local-path-input" class="clean-input" type="text" value="${escapeHtml(a.system1_local_model_path || "")}" placeholder="Use default model" title="Default path: &lt;appdata&gt;/models/jevk5-4b-v0.3-Q4_K_M.gguf" />
                <button type="button" id="s1-save-local-btn" class="primary-btn">Save</button>
              </div>
            </div>
            <div class="conn-test-row">
              <button type="button" id="s1-test-btn" class="ghost-btn test-conn-btn" ${t.pending ? "disabled" : ""}>
                ${t.pending ? "Testing..." : "Test decision model"}
              </button>
              ${testResultHtml}
            </div>
          </div>`;
      } else {
        const keyHint = a.system1_key_hint;
        const fromEnvironment = String(keyHint).startsWith("From ");
        const shared = String(keyHint).startsWith("Shared ");
        const keySource = fromEnvironment ? "Environment" : shared ? "Shared" : "✓ Saved";
        const keyDetail = fromEnvironment ? keyHint.slice("From ".length) :
          shared ? keyHint.slice("Shared ".length) : keyHint;
        const presetsHtml = DECISION_API_PRESETS.map((p) => {
          const active = a.system1_base_url === p.url && a.system1_model === p.model && dialect === p.dialect;
          return `<button type="button" class="preset-chip ${active ? "active" : ""}" data-s1-preset="${escapeHtml(p.label)}" aria-pressed="${active}">${escapeHtml(p.label)}</button>`;
        }).join("");
        const dialectTabs = DECISION_DIALECTS.map((d) =>
          `<button type="button" class="prov-tab ${dialect === d.id ? "active" : ""}" data-s1-dialect="${d.id}" aria-pressed="${dialect === d.id}">${escapeHtml(d.label)}</button>`
        ).join("");

        const keyControlHtml = keyHint && !state.editingSystem1Key
          ? `<div class="saved-key-row" role="group" aria-labelledby="s1-key-caption s1-key-source">
               <span class="saved-key-mask">${escapeHtml(keyDetail)}</span>
               <div class="saved-key-actions">
                 <button type="button" id="s1-replace-key-btn" class="ghost-btn">Replace key</button>
                 ${!fromEnvironment && !shared ? `<button type="button" id="s1-clear-key-btn" class="ghost-btn">Remove</button>` : ""}
               </div>
             </div>`
          : `<div class="input-row">
               <input id="s1-api-key-input" class="clean-input" type="password" autocomplete="off" placeholder="Key if required" />
               <button type="button" id="s1-save-api-btn" class="primary-btn">Save</button>
               ${keyHint ? `<button type="button" id="s1-cancel-key-btn" class="ghost-btn">Cancel</button>` : ""}
             </div>`;

        bodyHtml = `
          <div class="decision-config" onclick="event.stopPropagation()">
            ${modeTabs}
            <div class="setting-desc" id="decision-api-data">This API can receive commands, app names and control labels. Charges may apply.</div>
            <div class="field-group">
              <span class="field-label">Quick presets</span>
              <div class="preset-chips" role="group" aria-label="Decision API presets">${presetsHtml}</div>
            </div>
            <div class="field-group">
              <span class="field-label">Protocol</span>
              <div class="provider-tabs decision-tabs-3" role="group" aria-label="Decision API protocol">${dialectTabs}</div>
            </div>
            <div class="field-row-2">
              <div class="field-group">
                <label for="s1-api-url-input" class="field-label">Endpoint base URL</label>
                <input id="s1-api-url-input" class="clean-input" type="url" value="${escapeHtml(a.system1_base_url || "")}" placeholder="https://api.openai.com/v1" />
              </div>
              <div class="field-group">
                <label for="s1-api-model-input" class="field-label">Decision model ID</label>
                <input id="s1-api-model-input" class="clean-input" type="text" value="${escapeHtml(a.system1_model || "")}" placeholder="gpt-6-luna" />
              </div>
            </div>
            <div class="field-group">
              <div class="field-header">
                ${keyHint && !state.editingSystem1Key
                  ? `<span id="s1-key-caption" class="field-label">Decision API key</span>
                     <span id="s1-key-source" class="saved-badge">${keySource}</span>`
                  : `<label for="s1-api-key-input" class="field-label">Decision API key</label>`}
              </div>
              ${keyControlHtml}
            </div>
            <div class="conn-test-row">
              ${keyHint && !state.editingSystem1Key ? `<button type="button" id="s1-save-api-btn" class="primary-btn">Save</button>` : ""}
              <button type="button" id="s1-test-btn" class="ghost-btn test-conn-btn" ${t.pending ? "disabled" : ""}>
                ${t.pending ? "Testing..." : "Test decision model"}
              </button>
              ${testResultHtml}
            </div>
          </div>`;
      }
    }

    card.innerHTML = `
      <div id="system1-row" class="setting-row toggle-row clickable-row">
        <div class="setting-copy">
          <div class="setting-title">Fast decision model</div>
          <div id="system1-status-desc" class="setting-desc">${escapeHtml(statusLine)}</div>
        </div>
        <button type="button" id="system1-toggle-btn" class="switch-btn ${enabled ? "on" : ""}" role="switch" aria-checked="${enabled}" aria-label="Fast decision model">
          <span class="switch-knob"></span>
        </button>
      </div>
      ${bodyHtml}`;

    // Do not let a second click on the old form re-enable a provider
    // while its replacement is being saved.
    if (state.modelWrites) {
      card.querySelectorAll("button, input, select").forEach(el => { el.disabled = true; });
      return;
    }

    const s1Toggle = $("system1-toggle-btn");
    if (s1Toggle) {
      s1Toggle.addEventListener("click", (e) => {
        e.stopPropagation();
        toggleSystemOne();
      });
    }
    const s1Row = $("system1-row");
    if (s1Row) {
      s1Row.addEventListener("click", () => toggleSystemOne());
    }

    card.querySelectorAll("[data-s1-mode]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const nextMode = btn.dataset.s1Mode;
        state.editingSystem1Key = false;
        state.decisionTest = { pending: false, ok: null, message: "", hint: "" };
        saveDecisionModelConfig({ enabled: true, mode: nextMode });
      });
    });

    card.querySelectorAll("[data-s1-preset]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const p = DECISION_API_PRESETS.find((x) => x.label === btn.dataset.s1Preset);
        if (!p) return;
        state.decisionTest = { pending: false, ok: null, message: "", hint: "" };
        if (!await saveDecisionModelConfig({
          enabled: true,
          mode: "api",
          dialect: p.dialect,
          base_url: p.url,
          model: p.model
        })) return;
      });
    });

    const saveLocalBtn = $("s1-save-local-btn");
    if (saveLocalBtn) {
      saveLocalBtn.addEventListener("click", async () => {
        const localPath = ($("s1-local-path-input").value || "").trim();
        if (!await saveDecisionModelConfig({ enabled: true, mode: "local", local_model_path: localPath })) return;
        showNotice("Saved local decision model settings.");
      });
    }

    let selectedProtocol = draft?.protocol ?? dialect;
    const collectApiPayload = () => {
      const urlVal = $("s1-api-url-input") ? ($("s1-api-url-input").value || "").trim() : state.auth.system1_base_url;
      const modelVal = $("s1-api-model-input") ? ($("s1-api-model-input").value || "").trim() : state.auth.system1_model;
      const keyInp = $("s1-api-key-input");
      const keyVal = keyInp ? (keyInp.value || "").trim() : "";
      const payload = {
        enabled: true,
        mode: "api",
        dialect: selectedProtocol,
        base_url: urlVal,
        model: modelVal
      };
      if (keyVal) payload.api_key = keyVal;
      return payload;
    };

    // Keep edited fields local until an explicit save. A different protocol
    // must never silently save a half-typed address or discard a replacement key.
    const changedApi = p => !!p.api_key || p.dialect !== dialect ||
      p.base_url !== (a.system1_base_url || "") || p.model !== (a.system1_model || "");
    const changedLocal = () => $("s1-local-path-input").value.trim() !== (a.system1_local_model_path || "");
    const refreshDraft = () => {
      const api = mode === "api" ? collectApiPayload() : null;
      const dirty = api ? changedApi(api) : changedLocal();
      // A pending test describes the last saved selection, never a later edit.
      state.decisionTest = { pending: false };
      card.querySelector(".conn-test-result")?.remove();
      const test = $("s1-test-btn");
      test.disabled = false;
      test.textContent = dirty ? "Save and test" : "Test decision model";
      if (!api) return;
      for (const btn of card.querySelectorAll("[data-s1-dialect], [data-s1-preset]")) {
        const p = DECISION_API_PRESETS.find(item => item.label === btn.dataset.s1Preset);
        const active = p ? p.dialect === api.dialect && p.url === api.base_url && p.model === api.model
                         : btn.dataset.s1Dialect === api.dialect;
        btn.classList.toggle("active", active);
        btn.setAttribute("aria-pressed", String(active));
      }
    };
    card.querySelectorAll("input").forEach(input => input.addEventListener("input", refreshDraft));
    card.querySelectorAll("[data-s1-dialect]").forEach(btn => {
      btn.addEventListener("click", () => {
        if (changedApi(collectApiPayload())) {
          selectedProtocol = btn.dataset.s1Dialect;
          refreshDraft();
        } else {
          saveDecisionModelConfig({ enabled: true, mode: "api", dialect: btn.dataset.s1Dialect });
        }
      });
    });

    // Only the non-secret destinations survive opening or closing the key
    // editor. Reverting to the saved URL could pair a new key with the wrong server.
    const draftDestination = () => ({
      url: $("s1-api-url-input").value,
      model: $("s1-api-model-input").value,
      protocol: selectedProtocol
    });
    $("s1-clear-key-btn")?.addEventListener("click", async () => {
      const edits = changedApi(collectApiPayload()) ? draftDestination() : null;
      state.editingSystem1Key = false;
      const cleared = await saveDecisionModelConfig({ clear_key: true });
      if (edits && cleared && !state.modelWrites && cleared.settings_revision === state.auth.settings_revision) {
        renderDecisionModelCard(edits);
        showNotice("Key removed. Your edited API settings are still unsaved.");
      }
    });
    const editKey = open => {
      const edits = draftDestination();
      state.editingSystem1Key = open;
      renderDecisionModelCard(edits);
      $(open ? "s1-api-key-input" : "s1-replace-key-btn")?.focus();
    };
    $("s1-replace-key-btn")?.addEventListener("click", () => editKey(true));
    $("s1-cancel-key-btn")?.addEventListener("click", () => editKey(false));
    if (draft && enabled && mode === "api") {
      $("s1-api-url-input").value = draft.url;
      $("s1-api-model-input").value = draft.model;
      refreshDraft();
    }

    const saveApiBtn = $("s1-save-api-btn");
    if (saveApiBtn) {
      saveApiBtn.addEventListener("click", async () => {
        state.editingSystem1Key = false;
        if (!await saveDecisionModelConfig(collectApiPayload())) return;
        showNotice("Saved decision API settings.");
      });
    }

    const testS1Btn = $("s1-test-btn");
    if (testS1Btn) {
      testS1Btn.addEventListener("click", async () => {
        if (!settingsReady()) return;
        // An unchanged test already has a checked receipt. Skip the extra
        // settings request, including the sidecar and status refresh.
        if (mode === "api") {
          const payload = collectApiPayload();
          state.editingSystem1Key = false;
          if (changedApi(payload) && !await saveDecisionModelConfig(payload)) return;
        } else if (changedLocal()) {
          const local_model_path = $("s1-local-path-input").value.trim();
          if (!await saveDecisionModelConfig({ enabled: true, mode: "local", local_model_path })) return;
        }
        if (!settingsReady()) return;
        const revision = state.settingsRevision;
        const pending = { pending: true, ok: null, message: "Testing decision model...", hint: "" };
        state.decisionTest = pending;
        renderDecisionModelCard();
        try {
          const sent = state.auth.settings_revision;
          const resp = await fetch("/api/credentials/decision-model/test", {
            method: "POST", headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ settings_revision: sent })
          });
          const data = await resp.json();
          if (state.settingsRevision !== revision) return;
          const edited = state.decisionTest !== pending;
          if (settingsConflict(data, sent)) {
            showNotice(edited ? "Model settings changed. The form was reset. Review the destination before editing again." : data.error);
            return;
          }
          if (edited) return;
          const ok = resp.ok && data.ok === true;
          state.decisionTest = {
            pending: false,
            ok,
            message: ok ? data.message || "Connected" :
              (data.ok === false && data.message) || data.error || "Test failed",
            hint: data.hint || ""
          };
        } catch (_) {
          if (state.settingsRevision !== revision || state.decisionTest !== pending) return;
          state.decisionTest = {
            pending: false,
            ok: false,
            message: "Could not reach Slipstream engine.",
            hint: ""
          };
        }
        renderDecisionModelCard();
      });
    }
  }

  function toggleSystemOne() {
    const next = state.auth.system1_enabled === false;
    saveDecisionModelConfig({ enabled: next });
  }

  async function saveRealtimeGpuConfig(payload) {
    if (state.modelWrites) return false;
    state.realtimeGpuTest = { pending: false, ok: null, message: "", hint: "" };
    return saveModelSetting("realtime-gpu", payload);
  }

  function renderRealtimeGpuSwitchPills() {
    const on = state.auth.realtime_gpu_enabled === true && state.auth.realtime_gpu_configured === true;
    const configured = state.auth.realtime_gpu_configured === true;
    const busy = state.modelWrites > 0;
    const modelLabel = state.auth.realtime_gpu_model || "GPU";
    const barBtn = $("bar-gpu-btn");
    if (barBtn) {
      barBtn.disabled = busy;
      barBtn.classList.toggle("active", on);
      barBtn.setAttribute("aria-checked", String(on));
      barBtn.textContent = on ? "GPU · On" : "GPU";
      barBtn.title = on
        ? `Real-Time GPU active (${modelLabel}). Click to turn off.`
        : configured
          ? `Turn on Real-Time GPU backend (${modelLabel}).`
          : "Configure a Real-Time GPU backend in Models.";
    }
    const compBtn = $("composer-gpu-btn");
    const compLabel = $("composer-gpu-label");
    if (compBtn && compLabel) {
      compBtn.disabled = busy;
      compBtn.classList.toggle("active", on);
      compBtn.setAttribute("aria-checked", String(on));
      compLabel.textContent = on ? "GPU · On" : "GPU";
      compBtn.title = on
        ? `Real-Time GPU active (${modelLabel}). Click to turn off.`
        : configured
          ? `Turn on Real-Time GPU backend (${modelLabel}).`
          : "Configure a Real-Time GPU backend in Models.";
    }
  }

  async function toggleRealtimeGpu(fromQuickBar = false) {
    const a = state.auth;
    if (a.realtime_gpu_enabled) {
      const ok = await saveRealtimeGpuConfig({ enabled: false });
      if (ok && fromQuickBar) showNotice("Real-Time GPU backend turned off. Using your main model.");
      return;
    }
    if (!a.realtime_gpu_configured) {
      state.realtimeGpuExpanded = true;
      if (fromQuickBar) {
        if (state.windowMode !== "full") setWindowMode("full");
        switchView("models");
        showNotice("Enter your Linux rig or FlashCUA GPU server address below, then save to turn on GPU mode.");
      }
      renderRealtimeGpuCard();
      $("rt-gpu-url-input")?.focus();
      return;
    }
    const ok = await saveRealtimeGpuConfig({ enabled: true });
    if (ok && fromQuickBar) {
      showNotice(`Real-Time GPU backend active (${a.realtime_gpu_model || "streaming GPU"}).`);
    }
  }

  function renderRealtimeGpuCard(draft = null) {
    const card = $("realtime-gpu-card");
    if (!card) return;
    const a = state.auth;
    const enabled = a.realtime_gpu_enabled === true;
    const configured = a.realtime_gpu_configured === true;
    const expanded = state.realtimeGpuExpanded;
    const proto = (draft?.protocol || a.realtime_gpu_protocol || "openai_stream").toLowerCase() === "ninfer_serialized"
      ? "ninfer_serialized"
      : "openai_stream";
    const fallbackOn = a.realtime_gpu_fallback_to_primary !== false;
    const t = state.realtimeGpuTest || {};

    let statusLine = "Off — using your main model with live SSE streaming and thumbnail history.";
    if (enabled && configured) {
      const pName = proto === "ninfer_serialized" ? "FlashCUA ninfer" : "Streaming GPU";
      const mName = a.realtime_gpu_model || "qwen4-35b-a3b";
      statusLine = `On — ${pName} (${mName}). All Mac safety gates stay active.`;
    } else if (configured) {
      statusLine = `Ready (${a.realtime_gpu_model || "GPU server"}) — switch on anytime for low-latency streaming.`;
    }

    const testResultHtml = t.message
      ? `<div role="status" class="conn-test-result ${t.ok === true ? "ok" : t.ok === false ? "err" : ""}">
           <span>${escapeHtml(t.message)}</span>
           ${t.hint ? `<span class="conn-test-hint">${escapeHtml(t.hint)}</span>` : ""}
         </div>`
      : "";

    let bodyHtml = "";
    if (expanded) {
      const keyHint = a.realtime_gpu_key_hint;
      const fromEnv = String(keyHint || "").startsWith("From ");
      const shared = String(keyHint || "").startsWith("Shared ");
      const keySource = fromEnv ? "Environment" : shared ? "Shared" : "✓ Saved";
      const keyDetail = fromEnv
        ? keyHint.slice("From ".length)
        : shared
          ? keyHint.slice("Shared ".length)
          : keyHint;
      const keyControlHtml = keyHint && !state.editingRealtimeGpuKey
        ? `<div class="saved-key-row" role="group" aria-labelledby="rt-gpu-key-caption rt-gpu-key-source">
             <span class="saved-key-mask">${escapeHtml(keyDetail)}</span>
             <div class="saved-key-actions">
               <button type="button" id="rt-gpu-replace-key-btn" class="ghost-btn">Replace key</button>
               ${!fromEnv && !shared ? `<button type="button" id="rt-gpu-clear-key-btn" class="ghost-btn">Remove</button>` : ""}
             </div>
           </div>`
        : `<div class="input-row">
             <input id="rt-gpu-key-input" class="clean-input" type="password" autocomplete="off" placeholder="Optional bearer token" />
             <button type="button" id="rt-gpu-save-btn" class="primary-btn">Save</button>
             ${keyHint ? `<button type="button" id="rt-gpu-cancel-key-btn" class="ghost-btn">Cancel</button>` : ""}
           </div>`;

      bodyHtml = `
        <div class="decision-config" onclick="event.stopPropagation()">
          <div class="setting-desc">Connect a dedicated GPU backend (e.g. your Linux rig running FlashCUA ninfer or a streaming vision server) without replacing your main model.</div>
          <div class="field-group">
            <span class="field-label">Streaming protocol</span>
            <div class="provider-tabs decision-tabs-2" role="group" aria-label="Real-Time GPU protocol">
              <button type="button" class="prov-tab ${proto === "openai_stream" ? "active" : ""}" data-rt-proto="openai_stream" aria-pressed="${proto === "openai_stream"}">Streaming OpenAI</button>
              <button type="button" class="prov-tab ${proto === "ninfer_serialized" ? "active" : ""}" data-rt-proto="ninfer_serialized" aria-pressed="${proto === "ninfer_serialized"}">FlashCUA ninfer</button>
            </div>
          </div>
          <div class="field-row-2">
            <div class="field-group">
              <label for="rt-gpu-url-input" class="field-label">GPU server URL</label>
              <input id="rt-gpu-url-input" class="clean-input" type="url" value="${escapeHtml(draft?.url ?? (a.realtime_gpu_url || ""))}" placeholder="${proto === "ninfer_serialized" ? "http://gpu-server.local:8000" : "https://your-rig.ts.net:8447/v1"}" />
            </div>
            <div class="field-group">
              <label for="rt-gpu-model-input" class="field-label">Vision model ID</label>
              <input id="rt-gpu-model-input" class="clean-input" type="text" value="${escapeHtml(draft?.model ?? (a.realtime_gpu_model || ""))}" placeholder="qwen4-35b-a3b" />
            </div>
          </div>
          <div class="field-group">
            <div class="field-header">
              ${keyHint && !state.editingRealtimeGpuKey
                ? `<span id="rt-gpu-key-caption" class="field-label">Bearer token (optional)</span>
                   <span id="rt-gpu-key-source" class="saved-badge">${keySource}</span>`
                : `<label for="rt-gpu-key-input" class="field-label">Bearer token (optional)</label>`}
            </div>
            ${keyControlHtml}
          </div>
          <div class="setting-row toggle-row" style="padding: 8px 0 4px;">
            <div class="setting-copy">
              <div class="setting-title" style="font-size:13px;">Fall back to main model if offline</div>
              <div class="setting-desc">Keeps Slipstream working seamlessly if your GPU server is asleep or busy.</div>
            </div>
            <button type="button" id="rt-gpu-fallback-btn" class="switch-btn ${fallbackOn ? "on" : ""}" role="switch" aria-checked="${fallbackOn}" aria-label="Fall back to main model if offline">
              <span class="switch-knob"></span>
            </button>
          </div>
          <div class="conn-test-row">
            ${keyHint && !state.editingRealtimeGpuKey ? `<button type="button" id="rt-gpu-save-btn" class="primary-btn">Save</button>` : ""}
            <button type="button" id="rt-gpu-test-btn" class="ghost-btn test-conn-btn" ${t.pending ? "disabled" : ""}>
              ${t.pending ? "Testing..." : "Test GPU backend"}
            </button>
            ${testResultHtml}
          </div>
        </div>`;
    }

    card.innerHTML = `
      <div id="rt-gpu-row" class="setting-row toggle-row clickable-row" role="button" tabindex="0" aria-expanded="${expanded}">
        <div class="setting-copy">
          <div class="setting-title">Real-Time GPU backend</div>
          <div class="setting-desc">${escapeHtml(statusLine)}</div>
        </div>
        <button type="button" id="rt-gpu-toggle-btn" class="switch-btn ${enabled ? "on" : ""}" role="switch" aria-checked="${enabled}" aria-label="Real-Time GPU backend">
          <span class="switch-knob"></span>
        </button>
      </div>
      ${bodyHtml}`;

    if (state.modelWrites) {
      card.querySelectorAll("button, input").forEach((el) => { el.disabled = true; });
      return;
    }

    $("rt-gpu-toggle-btn")?.addEventListener("click", (e) => {
      e.stopPropagation();
      toggleRealtimeGpu(false);
    });
    const toggleExpand = () => {
      state.realtimeGpuExpanded = !expanded;
      renderRealtimeGpuCard();
    };
    $("rt-gpu-row")?.addEventListener("click", toggleExpand);
    $("rt-gpu-row")?.addEventListener("keydown", (e) => {
      if (e.target?.id === "rt-gpu-row" && (e.key === "Enter" || e.key === " ")) {
        e.preventDefault();
        toggleExpand();
      }
    });

    if (!expanded) return;

    let selectedProto = proto;
    const collectPayload = (enableOverride = null) => {
      const urlVal = ($("rt-gpu-url-input")?.value || "").trim();
      const modelVal = ($("rt-gpu-model-input")?.value || "").trim();
      const keyVal = ($("rt-gpu-key-input")?.value || "").trim();
      const payload = {
        protocol: selectedProto,
        url: urlVal,
        model: modelVal
      };
      if (enableOverride !== null) payload.enabled = enableOverride;
      if (keyVal) payload.api_key = keyVal;
      return payload;
    };
    const isDirty = (p) => !!p.api_key
      || p.protocol !== (a.realtime_gpu_protocol || "openai_stream")
      || p.url !== (a.realtime_gpu_url || "")
      || p.model !== (a.realtime_gpu_model || "");
    const invalidateGpuDraftTest = () => {
      state.realtimeGpuTest = { pending: false, ok: null, message: "", hint: "" };
      card.querySelector(".conn-test-result")?.remove();
      const tb = $("rt-gpu-test-btn");
      if (tb) {
        tb.disabled = false;
        tb.textContent = isDirty(collectPayload()) ? "Save and test" : "Test GPU backend";
      }
    };
    card.querySelectorAll("input").forEach((inp) => inp.addEventListener("input", invalidateGpuDraftTest));

    card.querySelectorAll("[data-rt-proto]").forEach((btn) => {
      btn.addEventListener("click", () => {
        selectedProto = btn.dataset.rtProto;
        state.realtimeGpuTest = { pending: false, ok: null, message: "", hint: "" };
        renderRealtimeGpuCard({
          protocol: selectedProto,
          url: $("rt-gpu-url-input")?.value || "",
          model: $("rt-gpu-model-input")?.value || ""
        });
      });
    });

    $("rt-gpu-fallback-btn")?.addEventListener("click", () => {
      saveRealtimeGpuConfig({ fallback_to_primary: !fallbackOn });
    });

    const draftDestination = () => ({
      protocol: selectedProto,
      url: $("rt-gpu-url-input")?.value || "",
      model: $("rt-gpu-model-input")?.value || ""
    });
    $("rt-gpu-replace-key-btn")?.addEventListener("click", () => {
      const cur = draftDestination();
      state.editingRealtimeGpuKey = true;
      renderRealtimeGpuCard(cur);
      $("rt-gpu-key-input")?.focus();
    });
    $("rt-gpu-cancel-key-btn")?.addEventListener("click", () => {
      const cur = draftDestination();
      state.editingRealtimeGpuKey = false;
      renderRealtimeGpuCard(cur);
    });
    $("rt-gpu-clear-key-btn")?.addEventListener("click", async () => {
      const edits = isDirty(collectPayload()) ? draftDestination() : null;
      state.editingRealtimeGpuKey = false;
      const cleared = await saveRealtimeGpuConfig({ clear_key: true });
      if (!cleared) return;
      if (edits && !state.modelWrites && cleared.settings_revision === state.auth.settings_revision) {
        renderRealtimeGpuCard(edits);
        showNotice("Token removed. Your edited GPU settings are still unsaved.");
      } else {
        showNotice("Removed Real-Time GPU token.");
      }
    });

    $("rt-gpu-save-btn")?.addEventListener("click", async () => {
      state.editingRealtimeGpuKey = false;
      const p = collectPayload();
      if (!await saveRealtimeGpuConfig(p)) return;
      showNotice("Saved Real-Time GPU backend settings.");
    });

    $("rt-gpu-test-btn")?.addEventListener("click", async () => {
      if (!settingsReady()) return;
      const p = collectPayload();
      state.editingRealtimeGpuKey = false;
      if (isDirty(p) && !await saveRealtimeGpuConfig(p)) return;
      if (!settingsReady()) return;
      const revision = state.settingsRevision;
      const pending = { pending: true, ok: null, message: "Testing GPU backend...", hint: "" };
      state.realtimeGpuTest = pending;
      renderRealtimeGpuCard();
      try {
        const sent = state.auth.settings_revision;
        const resp = await fetch("/api/credentials/realtime-gpu/test", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ settings_revision: sent })
        });
        const data = await resp.json();
        if (state.settingsRevision !== revision) return;
        const edited = state.realtimeGpuTest !== pending;
        if (settingsConflict(data, sent)) {
          showNotice(edited ? "Model settings changed. The form was reset." : (data.error || "Settings changed."));
          return;
        }
        if (edited) return;
        const ok = resp.ok && data.ok === true;
        state.realtimeGpuTest = {
          pending: false,
          ok,
          message: ok ? (data.message || "Connected") : (data.message || data.error || "Test failed"),
          hint: data.hint || ""
        };
      } catch (_) {
        if (state.settingsRevision !== revision || state.realtimeGpuTest !== pending) return;
        state.realtimeGpuTest = {
          pending: false,
          ok: false,
          message: "Could not reach Slipstream engine.",
          hint: ""
        };
      }
      renderRealtimeGpuCard();
    });
  }

  // A permission, subscription or decision-model request can return a full
  // snapshot obtained before a newer server save. Only apply its own fields.
  function applyStatusGroup(data, fields) {
    for (const key of Object.keys(state.auth)) {
      if (fields.test(key) && Object.hasOwn(data, key)) state.auth[key] = data[key];
    }
  }

  function connectionEndpoint(route, provider) {
    if (route === "local") return state.auth.local_server_url || "auto-detect loopback (127.0.0.1)";
    if (route === "remote") return state.auth.remote_server_url;
    if (provider === "custom") return state.auth.custom_base_url;
    return null;
  }

  function hasSettingsReceipt(status) {
    return typeof status?.settings_revision === "string" &&
      /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i.test(status.settings_revision);
  }

  // Another window changed one of the destinations. Refresh what Models
  // shows, but don't replay a command or confirm that choice on its behalf.
  function settingsConflict(data, sent) {
    if (data?.settings_changed !== true || !sent || sent !== state.auth.settings_revision) return false;
    retireVoice();
    ++state.settingsGeneration;
    ++state.settingsRevision;
    state.auth.settings_revision = null;
    state.modelConfirmed = false;
    state.lastConnections.clear();
    state.catalogRequests.clear();
    state.catalogByProvider = {};
    state.connTest = { pending: false };
    state.decisionTest = { pending: false };
    state.realtimeGpuTest = { pending: false, ok: null, message: "", hint: "" };
    updateTopStatusBadge();
    loadAuthStatus(false);
    return true;
  }

  function settingsReady(draft) {
    const missingAccount = state.modelId === "subscription" &&
      (!state.auth.codex_selected || !state.auth.codex_cli_available);
    if (!state.modelWrites && !missingAccount && state.modelConfirmed && hasSettingsReceipt(state.auth) &&
        state.auth.selected_envelope === state.modelId) return true;
    const bar = state.windowMode === "bar";
    const field = $(bar ? "bar-input" : "composer-input");
    if (draft && !field.value) field.value = draft;
    const message = state.modelWrites
      ? "Saving model settings. Try again when the save finishes."
      : missingAccount && !state.auth.codex_cli_available
      ? "Install Codex or the Codex CLI, or choose another model in Models."
      : missingAccount ? "Choose Use Codex in Models or select another model."
      : "Choose a model in Models to confirm where commands go.";
    showCommandNotice(message);
    return false;
  }

  // A saved credential may change without changing the public provider or ID.
  // Invalidate before the write, including when the response is lost. A test
  // is safe to start again only after every write for this connection ends.
  async function saveModelSetting(setting, payload) {
    retireVoice();
    const route = setting === "api-key" ? "cloud" :
      setting === "select" ? (payload.provider ? payload.envelope : null) :
      (setting === "decision-model" || setting === "realtime-gpu") ? null : setting;
    if (route) {
      state.connectionWrites.set(route, (state.connectionWrites.get(route) || 0) + 1);
      state.lastConnections.delete(route);
      const provider = route === "cloud" ? payload.provider : route;
      if (provider && (setting !== "select" || payload.model === undefined || payload.custom_base_url !== undefined)) {
        state.catalogRequests.delete(provider);
        delete state.catalogByProvider[provider];
      }
      if (state.connTest.envelope === route) state.connTest = { pending: false };
      const button = $("test-conn-btn-" + route);
      if (button) {
        button.disabled = true;
        button.textContent = "Test connection";
        button.parentElement.querySelector(".conn-test-result")?.remove();
      }
      renderConnectionResults();
    }
    // Serialize writes. The backend may spend different amounts of time
    // collecting status after it has committed each update.
    const generation = state.settingsGeneration;
    const previous = state.settingsTail;
    let done;
    state.settingsTail = new Promise(resolve => { done = resolve; });
    state.settingsRevision++;
    state.modelWrites++;
    if (state.decisionTest.pending || setting === "api-key" || payload.custom_base_url !== undefined) {
      state.decisionTest = { pending: false };
    }
    if (state.realtimeGpuTest.pending || setting === "realtime-gpu") {
      state.realtimeGpuTest = { pending: false, ok: null, message: "", hint: "" };
    }
    updateTopStatusBadge();
    renderRealtimeGpuSwitchPills();
    await previous;
    // A follow-up decision setting must never confirm an earlier failed
    // route selection. Only an explicit reselect can clear that failure.
    const wasConfirmed = state.modelConfirmed;
    const expected = setting === "select" ? payload.envelope :
      setting === "api-key" && !payload.clear ? "cloud" :
      ["remote", "local", "subscription"].includes(setting) ? setting : state.modelId;
    state.modelConfirmed = false;
    try {
      if (generation !== state.settingsGeneration) return null;
      if (!hasSettingsReceipt(state.auth)) {
        loadAuthStatus(false);
        showNotice("Check Models before saving this selection.");
        return null;
      }
      const sent = state.auth.settings_revision;
      const url = setting === "subscription" ? "/api/auth/chatgpt" : "/api/credentials/" + setting;
      const resp = await fetch(url, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ ...payload, settings_revision: sent })
      });
      const data = await resp.json();
      // A response from an earlier save cannot acknowledge a replacement
      // model loaded after another command or probe reported a conflict.
      if (generation !== state.settingsGeneration) return null;
      if (settingsConflict(data, sent)) {
        showNotice(data.error);
        return null;
      }
      const status = ["local", "remote", "subscription"].includes(setting) ? data.status : data;
      const accountMismatch = setting === "subscription" &&
        (data.ok !== true || status?.codex_selected !== (payload.method === "codex"));
      if (!resp.ok || accountMismatch || !hasSettingsReceipt(status) || !MODELS.some(m => m.id === status?.selected_envelope) ||
          status.selected_envelope !== expected) {
        if ((setting === "decision-model" || setting === "realtime-gpu") && resp.status >= 400 && resp.status < 500) {
          state.modelConfirmed = wasConfirmed;
        }
        showNotice(data.error || "Could not confirm the model. Choose a model again.");
        return null;
      }
      Object.assign(state.auth, status);
      state.modelId = status.selected_envelope;
      state.modelConfirmed = wasConfirmed || setting === "select" || setting === "subscription";
      return data;
    } catch (_) {
      showNotice("Could not confirm the model. Choose a model again.");
      return null;
    } finally {
      --state.modelWrites;
      done();
      updateTopStatusBadge();
      renderRealtimeGpuCard();
      renderRealtimeGpuSwitchPills();
      if (route) {
        const left = state.connectionWrites.get(route) - 1;
        if (left) state.connectionWrites.set(route, left);
        else {
          state.connectionWrites.delete(route);
          const button = $("test-conn-btn-" + route);
          if (button) button.disabled = state.connTest.pending;
        }
      }
    }
  }

  async function persistModelSelection(payload) {
    const data = await saveModelSetting("select", payload);
    if (data && (payload.model === undefined || payload.custom_base_url !== undefined)) {
      fetchSelectedCatalog();
    }
    updateTopStatusBadge();
    renderModels();
  }

  function selectEnvelope(id) {
    state.showCustomModelInput = false;
    state.connTest = { pending: false, envelope: null, ok: null, message: "", hint: "" };
    persistModelSelection({ envelope: id });
  }

  function fetchSelectedCatalog() {
    // Wait for saved settings, including a direct launch into Models.
    if (!state.modelConfirmed || state.modelWrites || state.modelId === "subscription") return;
    const provider = state.modelId === "cloud" ? state.auth.active_provider : state.modelId;
    if (!state.catalogRequests.has(provider)) fetchLiveModelsForProvider(provider);
  }

  async function fetchLiveModelsForProvider(provider) {
    const route = provider === "local" || provider === "remote" ? provider : "cloud";
    if (!provider || !hasSettingsReceipt(state.auth) || state.connectionWrites.has(route)) return;
    const revision = state.settingsRevision;
    const request = { endpoint: connectionEndpoint(route, provider), receipt: state.auth.settings_revision };
    state.catalogRequests.set(provider, request);
    let models;
    try {
      const resp = await fetch(`/api/providers/models?provider=${encodeURIComponent(provider)}&settings_revision=${request.receipt}`);
      const data = await resp.json();
      // A save supersedes a diagnostic before its response can invalidate
      // this client. The save itself checks for competing changes.
      if (state.catalogRequests.get(provider) !== request) return;
      if (revision === state.settingsRevision && settingsConflict(data, request.receipt)) {
        showNotice(data.error);
        return;
      }
      if (resp.ok) {
        if (Array.isArray(data.models)) {
          models = provider === "local"
            ? data.models.filter(m => typeof m?.id === "string" && m.id.trim())
            : data.models;
        }
      }
    } catch (_) {
      // Fall back to presets, never a stale discovery result.
    }
    if (state.catalogRequests.get(provider) !== request) return;
    state.catalogRequests.delete(provider);
    if (request.endpoint !== connectionEndpoint(route, provider)) return;
    if (models) state.catalogByProvider[provider] = models;
    else delete state.catalogByProvider[provider];
    if (state.view !== "models" || state.modelId !== route ||
        (route === "cloud" && state.auth.active_provider !== provider)) return;
    // A scan can finish while the user is editing a new URL or model ID.
    if (route === "local" && ($("local-url-input")?.value !== (state.auth.local_server_url || "") ||
        $("local-model-picker-custom-input"))) return;
    renderModels();
  }

  // Only one recognizer owns a command. A browser can queue callbacks
  // beyond abort(), and stop() may still produce one complete result.
  function renderVoiceUi() {
    const phase = state.speech?.phase;
    const listening = phase === "listening";
    const btn = $("voice-btn");
    btn.classList.toggle("listening", listening);
    btn.setAttribute("aria-pressed", String(listening));
    $("voice-label").textContent = listening ? "Listening" :
      phase === "starting" ? "Starting…" : phase === "finishing" ? "Finishing…" : "Voice";
    syncPillStatus();
  }

  function retireVoice(abort = true) {
    const attempt = state.speech;
    if (!attempt) return;
    state.speech = null;
    clearTimeout(attempt.timer);
    renderVoiceUi();
    if (!abort) return;
    try {
      if (typeof attempt.rec.abort === "function") attempt.rec.abort();
      else attempt.rec.stop();
    } catch (_) {
      // A cancelled recognizer no longer owns any callbacks.
    }
  }

  function voiceProblem(message) {
    if (state.windowMode === "pill") setWindowMode("bar");
    showCommandNotice(message);
  }

  function startVoice() {
    if (state.speech || runBlocked() || state.pendingConfirm) return;
    if (state.windowMode === "pill" && pillCanStop()) return;
    if (state.windowMode === "bar") {
      setWindowMode("pill");
      return;
    }
    if (state.windowMode === "full" && state.view !== "home") switchView("home");
    if (state.windowMode === "full") $("voice-btn").scrollIntoView({ block: "nearest" });
    if (!settingsReady()) {
      if (state.windowMode === "pill") voiceProblem("Check the selected model before starting voice.");
      return;
    }
    const SpeechRec = window.SpeechRecognition || window.webkitSpeechRecognition;
    const unavailable = "Voice is unavailable. Type your command instead.";
    if (!SpeechRec) return voiceProblem(unavailable);
    try {
      const rec = new SpeechRec();
      const attempt = {
        rec, phase: "starting", target: state.target, mode: state.mode,
        missionId: selectedMissionId(), settings: state.settingsRevision,
        command: commandRevision
      };
      state.speech = attempt;
      rec.continuous = false;
      rec.interimResults = false;
      rec.lang = "en-US";
      rec.onstart = () => {
        if (state.speech !== attempt || attempt.phase !== "starting") return;
        attempt.phase = "listening";
        renderVoiceUi();
      };
      rec.onresult = event => {
        if (state.speech !== attempt || attempt.phase === "starting") return;
        if (attempt.target !== state.target || attempt.mode !== state.mode ||
            attempt.missionId !== selectedMissionId() || attempt.settings !== state.settingsRevision ||
            attempt.command !== commandRevision || state.pendingConfirm || clearingThread ||
            state.running || state.stopRequests) {
          retireVoice();
          return;
        }
        // resultIndex identifies the first changed segment, not the start
        // of this utterance. Never put a partial result in a submit field.
        const results = Array.from(event.results || []);
        if (!results.length || results.some(part => part?.isFinal !== true ||
            typeof part[0]?.transcript !== "string" || !part[0].transcript.trim())) return;
        const text = results.map(part => part[0].transcript.trim()).join(" ");
        retireVoice();
        void runInstruction(text);
      };
      rec.onend = () => {
        if (state.speech === attempt) retireVoice(false);
      };
      rec.onerror = () => {
        if (state.speech !== attempt) return;
        retireVoice();
        voiceProblem("Voice input stopped. Check speech access or type your command.");
      };
      renderVoiceUi();
      rec.start();
    } catch (_) {
      retireVoice();
      voiceProblem(unavailable);
    }
  }

  function toggleVoice() {
    const attempt = state.speech;
    if (!attempt) return startVoice();
    if (attempt.phase !== "listening") return retireVoice();
    attempt.phase = "finishing";
    renderVoiceUi();
    // Drop a final callback that arrives after the user has moved on.
    attempt.timer = setTimeout(() => {
      if (state.speech === attempt) retireVoice();
    }, 5000);
    try {
      attempt.rec.stop();
    } catch (_) {
      retireVoice();
    }
  }

  let threadNotice = false;
  function showThreadNotice(...args) {
    showNotice(...args);
    threadNotice = true;
  }

  function showNotice(text, actionLabel, onAction) {
    threadNotice = false;
    $("notice-text").textContent = text;
    const act = $("notice-action");
    if (actionLabel && onAction) {
      act.textContent = actionLabel;
      act.classList.remove("hidden");
      act.onclick = onAction;
    } else {
      act.classList.add("hidden");
      act.onclick = null;
    }
    $("notice-bar").classList.remove("hidden");
    $("notice-bar").scrollTop = 0;
  }

  function hideNotice() {
    $("notice-bar").classList.add("hidden");
  }

  function addActivity(text, meta) {
    state.history.unshift({ text, meta });
    if (state.history.length > 16) state.history.pop();
    state.selectedRow = 0;
    // A conversation takes precedence over the fallback history list.
    if (!state.thread.length) renderActivity();
  }

  function openConfirm(details) {
    if (state.windowMode !== "full") {
      setWindowMode("full");
    }
    state.pendingConfirm = {
      ...details, mode: state.mode, submittedScope: state.target, missionId: selectedMissionId(),
      settingsRevision: state.settingsRevision
    };
    $("confirm-heading").textContent = details.heading;
    $("confirm-subject").textContent = details.subject;
    $("confirm-destination").textContent = details.destination;
    $("confirm-approve").textContent = details.buttonLabel;
    $("confirm-backdrop").classList.remove("hidden");
    $("confirm-cancel").focus();
  }

  function closeConfirm() {
    state.pendingConfirm = null;
    $("confirm-backdrop").classList.add("hidden");
  }

  async function openMacPrivacyPane(pane) {
    try {
      const resp = await fetch("/api/system/permissions/open", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ pane })
      });
      if (resp.ok) {
        const data = await resp.json();
        applyStatusGroup(data, /^(accessibility|screen_capture)_granted$/);
        renderPermissionControls();
      }
    } catch (_) {}
  }

  async function loadAuthStatus(confirm = true) {
    const revision = state.settingsRevision;
    try {
      const resp = await fetch("/api/credentials/status");
      if (resp.ok) {
        const data = await resp.json();
        if (state.settingsRevision !== revision) return;
        Object.assign(state.auth, data);
        const valid = hasSettingsReceipt(data) && MODELS.some(m => m.id === data.selected_envelope);
        state.modelConfirmed = confirm && valid;
        if (valid) state.modelId = data.selected_envelope;
        updateTopStatusBadge();
        renderModels();
        if (state.view === "models") fetchSelectedCatalog();
      }
    } catch (_) {
      // Standalone mode
    }
  }

  function formatLatency(ms) {
    return ms < 1000 ? `${ms} ms` : `${(ms / 1000).toFixed(1)}s`;
  }

  function formatElapsedShort(ms) {
    const totalSec = Math.max(0, Math.round((Number(ms) || 0) / 1000));
    if (totalSec < 60) return `${totalSec}s`;
    const mins = Math.floor(totalSec / 60);
    const secs = totalSec % 60;
    if (mins < 60) return `${mins}m ${secs}s`;
    const hrs = Math.floor(mins / 60);
    return `${hrs}h ${mins % 60}m`;
  }

  let missionRevision = 0;
  function invalidateMissionRequests() {
    clearTimeout(state.missionPollTimer);
    state.missionPollTimer = null;
    return ++missionRevision;
  }

  async function controlMission(action, missionId) {
    if (state.stopRequests) return;
    retireVoice();
    if (action === "resume" && (state.windowRequest?.cycle || !settingsReady())) return;
    const revision = invalidateMissionRequests();
    if (action === "dismiss") {
      if (state.activeMission) state.dismissedMissionId = state.activeMission.id;
      state.lastStopReleaseNotice = null;
      assignMission(null);
      renderMissionUi();
      if (state.windowMode === "bar") setBarToast(null);
      return;
    }
    if (action === "resume") state.lastStopReleaseNotice = null;
    if (action === "pause" && state.running) {
      ++commandRevision;
      setRunningUi(false);
      recordDiagnostics(null);
    }
    try {
      const sent = action === "resume" ? state.auth.settings_revision : undefined;
      const resp = await fetch("/api/missions/control", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action, mission_id: missionId, settings_revision: sent })
      });
      const data = await resp.json().catch(() => null);
      if (revision !== missionRevision) return;
      settingsConflict(data, sent);
      if (resp.ok && hasMissionField(data) &&
          (action !== "resume" || data.mission?.id === missionId)) {
        assignMission(data.mission);
        renderMissionUi();
        scheduleMissionPolling();
        return;
      }
      const message = resp.ok
        ? `Incomplete response from Slipstream engine for ${action} request.`
        : data?.error || `Could not ${action} this task. Check its current status.`;
      showCommandNotice(message);
    } catch (_) {
      if (revision !== missionRevision) return;
      const message = `Could not reach Slipstream engine to ${action} task.`;
      showCommandNotice(message);
    }
    scheduleMissionPolling(1500, true);
  }

  function hasMissionField(data) {
    return data && typeof data === "object" &&
      Object.prototype.hasOwnProperty.call(data, "mission") &&
      (data.mission === null ||
        (typeof data.mission === "object" && typeof data.mission.id === "string" &&
          typeof data.mission.status === "string"));
  }

  function assignMission(mission) {
    const previous = state.activeMission;
    if (previous?.id !== mission?.id || previous?.status !== mission?.status) retireVoice();
    state.activeMission = mission;
    syncPillStatus();
  }

  function renderMissionUi(barNotice = "") {
    const card = $("mission-card");
    if (!card) return;
    const m = state.activeMission;
    // The command has its own Stop. A task poll may update the full card,
    // but it cannot replace the pending command or claim its bar controls.
    const commandOwnsBar = state.running && state.liveExec;
    if (!m || m.id === state.dismissedMissionId) {
      card.classList.add("hidden");
      if (!commandOwnsBar && barOwner === "controls") setBarToast(state.lastStopReleaseNotice?.message || null);
      return;
    }

    const isRunning = m.status === "running";
    const isPaused = m.status === "paused" || m.status === "paused_human_gate";
    const isDone = !isRunning && !isPaused;

    const dot = $("mission-dot");
    dot.className = `mission-dot ${isPaused ? "paused" : isDone ? "done" : ""}`.trim();

    let titleText = m.active_milestone || "Running task";
    if (m.status === "paused_human_gate") titleText = "Needs your check to continue";
    else if (m.status === "paused") titleText = m.active_milestone ? `Paused · ${m.active_milestone}` : "Task paused";
    else if (m.status === "completed") titleText = m.paste_unverified ? "Paste unverified" : "Task finished";
    else if (m.status === "stopped") titleText = "Task stopped";
    $("mission-milestone").textContent = titleText;

    const statParts = [`Step ${m.step_count || 0}`];
    const committedCount =
      typeof m.ledger_committed_count === "number"
        ? m.ledger_committed_count
        : m.ledger_claimed_count || 0;
    if (Array.isArray(m.extracted_rows) && m.extracted_rows.length > 0) {
      statParts.push(`${m.extracted_rows.length} rows`);
    } else if (committedCount > 0) {
      statParts.push(`${committedCount} processed`);
    }
    statParts.push(formatElapsedShort(m.elapsed_ms));
    $("mission-stats").textContent = statParts.join(" · ");

    // Preserve stop/release warnings across BOTH terminal AND non-terminal states so polling a
    // still-running/paused mission after a persistence error never hides a skipped OS release warning!
    const stopReleaseOverride =
      state.lastStopReleaseNotice &&
      (!state.lastStopReleaseNotice.missionId || state.lastStopReleaseNotice.missionId === m.id)
        ? state.lastStopReleaseNotice.message
        : null;
    const baseBody = isDone && m.final_report
      ? m.final_report
      : (m.pause_reason || m.latest_action || m.goal || "");
    let bodyText = baseBody;
    if (stopReleaseOverride && (state.lastStopReleaseNotice.unverified || !baseBody)) {
      // The task snapshot may report a clean second release after the
      // first Stop consumed a warning. Both views must keep the warning.
      bodyText = stopReleaseOverride;
    } else if (stopReleaseOverride && !baseBody.includes(stopReleaseOverride)) {
      bodyText = `${baseBody} — ${stopReleaseOverride}`;
    }
    $("mission-latest").textContent = bodyText;
    const shotWrap = $("mission-screenshot-wrap");
    if (shotWrap) {
      const shotImg = $("mission-screenshot-img");
      const shotLink = $("mission-screenshot-link");
      const shotCap = $("mission-screenshot-caption");
      if (m.final_screenshot_name && m.id) {
        const versionKey = m.final_screenshot_sha256 || m.final_screenshot_name;
        const shotUrl = `/api/missions/screenshot?id=${encodeURIComponent(m.id)}&v=${encodeURIComponent(String(versionKey))}`;
        if (shotImg && shotImg.dataset.shotUrl !== shotUrl) {
          shotImg.dataset.shotUrl = shotUrl;
          delete shotImg.dataset.shotFailed;
          shotImg.onerror = () => {
            shotImg.dataset.shotFailed = shotUrl;
            shotWrap.classList.add("hidden");
          };
          shotImg.src = shotUrl;
        }
        if (shotLink) shotLink.href = shotUrl;
        if (shotCap) shotCap.textContent = `Saved screenshot: ~/Desktop/${m.final_screenshot_name}`;
        if (!shotImg || shotImg.dataset.shotFailed !== shotUrl) {
          shotWrap.classList.remove("hidden");
        }
      } else {
        shotWrap.classList.add("hidden");
        if (shotImg) {
          shotImg.onerror = null;
          delete shotImg.dataset.shotUrl;
          delete shotImg.dataset.shotFailed;
          shotImg.removeAttribute("src");
        }
        if (shotLink) shotLink.removeAttribute("href");
        if (shotCap) shotCap.textContent = "";
      }
    }
    $("mission-goal").textContent = m.goal || "";

    const eventsEl = $("mission-events-list");
    if (eventsEl) {
      const evs = Array.isArray(m.recent_events) ? m.recent_events.slice(-4) : [];
      if (evs.length > 0 && !isDone) {
        eventsEl.innerHTML = evs
          .map((ev, idx, arr) => {
            const isCur = idx === arr.length - 1;
            const msLabel = formatLatency(ev.latency_ms);
            return `<li class="live-step-item ${isCur ? "current" : ""}"><span class="live-step-text">#${ev.step} · ${escapeHtml(ev.action_summary || "")}</span><span class="live-step-time">${escapeHtml(msLabel)}</span></li>`;
          })
          .join("");
        eventsEl.classList.remove("hidden");
      } else {
        eventsEl.innerHTML = "";
        eventsEl.classList.add("hidden");
      }
    }
    updateComposerPlaceholders();

    const pauseBtn = $("mission-pause-btn");
    const stopBtn = $("mission-stop-btn");
    const copyBtn = $("mission-copy-btn");

    if (isDone) {
      pauseBtn.classList.add("hidden");
      stopBtn.textContent = "Dismiss";
      stopBtn.onclick = () => controlMission("dismiss");
      if (m.final_report) {
        copyBtn.classList.remove("hidden");
        copyBtn.onclick = async () => {
          try {
            await navigator.clipboard.writeText(m.final_report);
            copyBtn.textContent = "Copied";
            setTimeout(() => { copyBtn.textContent = "Copy report"; }, 1400);
          } catch (_) {}
        };
      } else {
        copyBtn.classList.add("hidden");
      }
    } else {
      copyBtn.classList.add("hidden");
      pauseBtn.classList.remove("hidden");
      pauseBtn.textContent = isPaused ? "Resume" : "Pause";
      pauseBtn.onclick = () => controlMission(isPaused ? "resume" : "pause", m.id);
      stopBtn.textContent = "Stop";
      stopBtn.onclick = emergencyStop;
    }

    card.classList.remove("hidden");

    if (state.windowMode === "bar" && !commandOwnsBar) {
      if (isDone) {
        setBarToast(bodyText, null, null, statParts.join(" · "));
      } else {
        showBarMessage("controls",
          [barNotice, bodyText].filter(Boolean).join(" ") ||
            (isPaused ? "Review this task before resuming." : "Waiting for an update."),
          isPaused ? "Resume" : "Pause",
          () => controlMission(isPaused ? "resume" : "pause", m.id),
          statParts.join(" · "),
          "Stop",
          emergencyStop,
          titleText
        );
      }
    }
  }

  function scheduleMissionPolling(delayMs = 650, forceRetry = false) {
    if (state.missionPollTimer) {
      clearTimeout(state.missionPollTimer);
      state.missionPollTimer = null;
    }
    const m = state.activeMission;
    if (forceRetry) {
      state.missionPollTimer = setTimeout(fetchMissionStatus, delayMs);
      return;
    }
    if (!m) return;
    if (
      m.status !== "completed" &&
      m.status !== "stopped" &&
      m.status !== "failed"
    ) {
      state.missionPollTimer = setTimeout(fetchMissionStatus, delayMs);
    }
  }

  async function fetchMissionStatus() {
    const revision = ++missionRevision;
    try {
      const resp = await fetch("/api/missions/status");
      if (revision !== missionRevision) return;
      if (resp.ok) {
        const data = await resp.json().catch(() => null);
        if (revision !== missionRevision) return;
        if (!hasMissionField(data)) {
          scheduleMissionPolling(2000, true);
          return;
        }
        const prevStatus = state.activeMission ? state.activeMission.status : null;
        assignMission(data.mission || null);
        if (state.activeMission) {
          renderMissionUi();
          if (
            prevStatus === "running" &&
            state.activeMission.status === "completed" &&
            state.activeMission.final_report
          ) {
            addActivity(
              state.activeMission.final_report,
              `Autonomous task · ${state.activeMission.step_count} steps`
            );
          }
          scheduleMissionPolling(650);
        } else {
          renderMissionUi();
          // A Stop without a task snapshot can be followed by an empty status poll.
          if (!state.running && barHasControls() && state.lastStopReleaseNotice) {
            setBarToast(state.lastStopReleaseNotice.message);
          }
          scheduleMissionPolling(3500, true);
        }
      } else {
        scheduleMissionPolling(2000, true);
      }
    } catch (_) {
      if (revision === missionRevision) scheduleMissionPolling(2000, true);
    }
  }

  // ReleasedReport has a specific success message. "Stopped", "cleared"
  // and warnings can also occur when a key-up never reached the OS.
  function stopReceipt(payload, ok) {
    const stopped = ok && payload?.stopped === true;
    const report = payload?.release;
    const detail = typeof report?.message === "string" ? report.message.trim() : "";
    const summary = typeof payload?.message === "string" ? payload.message.trim() : "";
    const standard = "All held keys, modifiers, and mouse buttons were released.";
    const affirmative = detail === standard || (report?.released === true && detail === "Keys released");
    const agrees = !summary || summary === detail || summary === "Stopped active task. " + detail ||
      summary === "Stopped by user. " + detail;
    const confirmed = stopped && affirmative && report.released !== false && agrees;
    let message = confirmed ? (summary || detail) : "";
    // Only translate an isolated skip. A second failure or a different summary
    // must keep the full warning, even if one release pass looked successful.
    const skipped = /^(?:Stopped (?:active task|by user)\. )?Skipped OS release delivery for [1-9]\d* exited or PID-reused bound process\(es\); cleared local held state\.$/.test(detail);
    if (stopped && agrees && skipped) {
      message = "Stopped. The target app closed or changed. Check for held keys or mouse buttons before continuing.";
    } else if (!confirmed) {
      const warning = [summary, detail].filter((line, i) =>
        line && !(i && summary.includes(line)) && line !== "Keys released")
        .map(line => line.replaceAll(standard, "").trim()).filter(Boolean).join(" ");
      message = (stopped ? "Stopped. Check for held keys or mouse buttons." :
        "Stop unconfirmed. Check for held keys or mouse buttons.") + (warning ? " " + warning : "");
    }
    return { stopped, confirmed, message,
      mission: stopped && hasMissionField(payload) ? payload.mission : undefined };
  }

  let commandRevision = 0;
  let pendingStops = null;
  async function emergencyStop() {
    const interrupted = ++commandRevision;
    const revision = invalidateMissionRequests();
    closeConfirm();
    if (!pendingStops) pendingStops = { warnings: new Set() };
    const batch = pendingStops;
    batch.revision = interrupted;
    ++state.stopRequests;
    cancelWindowLookup();
    retireVoice();
    syncPillStatus();
    let receipt;
    try {
      const releaseRequest = fetch("/api/barge-in", { method: "POST" });
      syncCommandButtons();
      if (state.running) stopLiveRunTracking();
      recordDiagnostics(null);
      const resp = await releaseRequest;
      receipt = stopReceipt(await resp.json().catch(() => null), resp.ok);
    } catch (_) {
      receipt = stopReceipt(null, false);
    } finally {
      --state.stopRequests;
      if (!state.stopRequests) pendingStops = null;
      syncCommandButtons();
      syncPillStatus();
    }
    // A warning can be consumed by any one of the overlapping Stops. Show it
    // immediately, but only the newest request owns the task and its controls.
    if (batch.revision !== commandRevision) return;
    if (!receipt.confirmed) batch.warnings.add(receipt.message);
    if (interrupted === commandRevision) {
      batch.latest = receipt;
      if (state.running) setRunningUi(false);
      if (revision === missionRevision) {
        if (receipt.mission !== undefined) assignMission(receipt.mission);
        else if (receipt.stopped) void fetchMissionStatus();
        else scheduleMissionPolling(1500, true);
      }
    }
    if (state.windowMode === "pill") setWindowMode("bar");
    const message = batch.warnings.size ? [...batch.warnings].join(" ") :
      state.stopRequests ? "Checking input release…" : batch.latest.message;
    state.lastStopReleaseNotice = {
      missionId: state.activeMission?.id || null, message,
      unverified: !!state.stopRequests || batch.warnings.size > 0
    };
    renderMissionUi();
    showNotice(message);
    if (state.windowMode !== "bar") setBarToast(null);
    else if (!state.activeMission || state.activeMission.id === state.dismissedMissionId) {
      setBarToast(message);
    }
    if (!state.stopRequests) {
      addActivity(batch.latest.stopped ? "Emergency stop" : "Stop unconfirmed",
        batch.warnings.size ? "Release unverified" : "Keys released");
    }
  }

  async function runInstruction(raw) {
    retireVoice();
    const rawPrompt = typeof raw === "string" ? raw : "";
    const prompt = rawPrompt.trim();
    if (!prompt || state.windowRequest?.cycle || state.running || state.stopRequests) return;
    const lower = prompt.toLowerCase();

    if (lower.includes("password") || lower.includes("credential")) {
      // Reject before setup can restore a draft. Never add this to replayable activity.
      const message = "Command skipped. Enter passwords directly in the target app.";
      if (state.windowMode === "pill") setWindowMode("full");
      showCommandNotice(message);
      return;
    }

    if (!settingsReady(rawPrompt)) return;
    if (clearingThread) {
      // Keep a final voice transcript as a draft. Never queue work across
      // a reset, an emergency stop or a target change.
      const field = $(state.windowMode === "bar" ? "bar-input" : "composer-input");
      if (!field.value) field.value = rawPrompt;
      return;
    }
    state.lastStopReleaseNotice = null;
    hideNotice();

    const target = state.target;
    if (
      state.askBeforeSensitive &&
      /\b(delete|remove|trash|send|pay|destroy|rebuild|resize|reboot|power off|droplet|server update)\b/i.test(lower)
    ) {
      openConfirm(parseSensitiveConfirm(rawPrompt, target));
      return;
    }

    await commitExecution(rawPrompt, target);
  }

  function isPlanOnly(status) {
    return status === "stopped" || status === "confirmation" ||
      status === "preview" || status === "permission";
  }

  function formatDslActionHuman(line, planned = false) {
    const t = String(line || "").trim();
    if (!t) return "";
    if (/^paste_tsv\b/i.test(t)) return planned ? "Paste table" : "Sent paste shortcut";
    let m = t.match(/^open_app\s+"([^"]+)"/i);
    if (m) return `${planned ? "Open" : "Opened"} ${m[1]}`;
    m = t.match(/^hotkey\s+(.+)$/i);
    if (m) return `${planned ? "Press" : "Pressed"} ${m[1].replace(/\bcmd\b/gi, "⌘").replace(/\bshift\b/gi, "⇧").replace(/\balt\b/gi, "⌥").replace(/\bctrl\b/gi, "⌃")}`;
    m = t.match(/^text\s+"([^"]*)"/i);
    if (m) {
      const clipped = m[1].length > 28 ? `${m[1].slice(0, 28)}…` : m[1];
      return `${planned ? "Type" : "Typed"} "${clipped}"`;
    }
    m = t.match(/^press\s+(.+)$/i);
    if (m) return `${planned ? "Press" : "Pressed"} ${m[1]}`;
    m = t.match(/^double_click\s+(.+)$/i);
    if (m) return `${planned ? "Double-click" : "Double-clicked"} ${m[1]}`;
    m = t.match(/^click\s+(.+)$/i);
    if (m) return `${planned ? "Click" : "Clicked"} ${m[1]}`;
    m = t.match(/^scroll\s+(.+)$/i);
    if (m) return planned ? "Scroll screen" : "Scrolled screen";
    m = t.match(/^sleep\s+(\d+)/i);
    if (m) return `${planned ? "Wait" : "Waited"} ${m[1]} ms`;
    return t;
  }

  function hasActiveMission() {
    return state.activeMission &&
      state.activeMission.id !== state.dismissedMissionId &&
      !["completed", "stopped", "failed"].includes(state.activeMission.status);
  }

  function selectedMissionId() {
    return hasActiveMission() && ["background", "drive"].includes(state.mode)
      ? state.activeMission.id : undefined;
  }

  function sameCommandScope(target, mode, missionId) {
    return target === state.target && mode === state.mode && missionId === selectedMissionId();
  }

  function updateComposerPlaceholders() {
    const activeNonTerminal = hasActiveMission();
    const hasThread = state.thread.length > 0;
    const comp = $("composer-input");
    const bar = $("bar-input");
    if (comp) {
      comp.placeholder = activeNonTerminal
        ? "Steer the active task…"
        : hasThread
        ? "Reply or give another command…"
        : "Enter a command...";
    }
    if (bar) {
      bar.placeholder = activeNonTerminal
        ? "Steer active task..."
        : hasThread
        ? "Reply or give a command…"
        : "Enter a command...";
    }
  }

  function liveElapsedLabel() {
    const elapsedMs = state.liveStartedAt !== null
      ? Math.max(0, performance.now() - state.liveStartedAt)
      : (state.liveExec?.elapsed_ms || 0);
    return `${(elapsedMs / 1000).toFixed(1)}s`;
  }

  // A clock tick never owns controls, warning text or native window sizing.
  function updateLiveClock(token) {
    if (!state.running || !state.liveExec || state.stopRequests || token !== state.livePollToken) return;
    let id = "live-run-elapsed";
    let text = liveElapsedLabel();
    if (state.windowMode === "bar") {
      if (barOwner !== "live") return;
      id = "bar-toast-meta";
      text = `${state.liveExec.target} · ${text}`;
    } else if (state.windowMode === "pill") {
      id = "pill-status-text";
      text = "Stop · " + text;
    }
    const el = $(id);
    if (el && el.textContent !== text) el.textContent = text;
  }

  // Compare only what the progress card renders. A poll can advance just the clock.
  function sameLiveProgress(before, after) {
    if (before.phase !== after.phase || before.detail !== after.detail) return false;
    const a = Array.isArray(before.steps) ? before.steps : [];
    const b = Array.isArray(after.steps) ? after.steps : [];
    if (a.length !== b.length) return false;
    for (let i = Math.max(0, a.length - 5); i < a.length; i++) {
      if (!a[i] || !b[i] || a[i].phase !== b[i].phase || a[i].detail !== b[i].detail ||
          a[i].elapsed_ms !== b[i].elapsed_ms) return false;
    }
    return true;
  }

  function renderLiveRunUi(updateBar = true) {
    const card = $("live-run-card");
    if (!card) return;
    if (!state.running || !state.liveExec) {
      card.classList.add("hidden");
      syncPillStatus();
      return;
    }

    const phase = state.liveExec.phase || "Working";
    const detail = state.liveExec.detail || `Working on ${state.liveExec.target}...`;
    const elapsedLabel = liveElapsedLabel();

    $("live-run-phase").textContent = phase;
    $("live-run-elapsed").textContent = elapsedLabel;
    $("live-run-detail").textContent = detail;

    const stepsList = $("live-run-steps");
    const steps = Array.isArray(state.liveExec.steps) ? state.liveExec.steps : [];
    if (steps.length > 0) {
      stepsList.innerHTML = steps
        .slice(-5)
        .map((s, idx, arr) => {
          const isCur = idx === arr.length - 1;
          const tSec = `${((Number(s.elapsed_ms) || 0) / 1000).toFixed(1)}s`;
          const text = s.detail ? `${s.phase} — ${s.detail}` : s.phase;
          return `<li class="live-step-item ${isCur ? "current" : ""}"><span class="live-step-text">${escapeHtml(text)}</span><span class="live-step-time">${escapeHtml(tSec)}</span></li>`;
        })
        .join("");
      stepsList.classList.remove("hidden");
    } else {
      stepsList.innerHTML = "";
      stepsList.classList.add("hidden");
    }

    card.classList.remove("hidden");
    syncPillStatus();

    if (updateBar && state.windowMode === "bar") {
      showBarMessage("live",
        detail,
        "Stop",
        () => emergencyStop(),
        `${state.liveExec.target} · ${elapsedLabel}`,
        null,
        null,
        phase
      );
    }
  }

  function matchesLiveCommand(command, data) {
    // Execution status is shared with other tabs and API clients. A fresh
    // response can refer to another command, even with the same prompt.
    return !!command?.progress_id && data?.active === true && Number.isSafeInteger(data.run_id) && data.run_id > 0 &&
      data.progress_id === command.progress_id &&
      data.mode === command.mode && data.target === command.target && data.prompt === command.prompt &&
      (command.run_id == null || data.run_id === command.run_id);
  }

  async function pollLiveExecutionStatus(token) {
    // An old request can finish while a different command is running.
    const current = () => state.running && token === state.livePollToken;
    if (!current()) return;
    try {
      const resp = await fetch("/api/execution/status");
      if (resp.ok && current()) {
        const data = await resp.json().catch(() => null);
        if (current() && matchesLiveCommand(state.liveExec, data)) {
          const clockOnly = sameLiveProgress(state.liveExec, data);
          state.liveExec = data;
          if (clockOnly) updateLiveClock(token);
          else renderLiveRunUi(!state.barHasToast || barOwner === "live");
        }
      }
    } catch (_) {
      // Keep local ticking state
    }
    if (current()) {
      state.livePollTimer = setTimeout(pollLiveExecutionStatus, 260, token);
    }
  }

  function startLiveRunTracking({ prompt, target, mode, progress_id }) {
    stopLiveRunTracking();
    state.liveStartedAt = performance.now();
    state.liveExec = {
      active: true,
      prompt,
      target,
      mode,
      progress_id,
      phase: "Starting",
      detail: `Preparing command on ${target}...`,
      elapsed_ms: 0,
      steps: [{ phase: "Starting", detail: `Preparing command on ${target}...`, elapsed_ms: 0 }]
    };
    renderLiveRunUi();
    state.livePollToken = Symbol();
    state.liveTickTimer = setInterval(updateLiveClock, 150, state.livePollToken);
    // Without an identifier, show local time and Stop only. The shared
    // status endpoint cannot distinguish identical submissions.
    if (progress_id) {
      state.livePollTimer = setTimeout(pollLiveExecutionStatus, 180, state.livePollToken);
    }
  }

  function stopLiveRunTracking() {
    state.livePollToken = null;
    if (state.livePollTimer) {
      clearTimeout(state.livePollTimer);
      state.livePollTimer = null;
    }
    if (state.liveTickTimer) {
      clearInterval(state.liveTickTimer);
      state.liveTickTimer = null;
    }
    state.liveExec = null;
    state.liveStartedAt = null;
    renderLiveRunUi();
  }

  async function loadThread() {
    const initialThread = state.thread;
    try {
      const resp = await fetch("/api/thread");
      if (resp.ok) {
        const data = await resp.json().catch(() => null);
        // The first response may arrive after a send or a New thread action.
        if (state.thread !== initialThread || initialThread.length) return;
        if (data && Array.isArray(data.turns)) {
          if (data.turns.length) retireVoice();
          state.thread = data.turns;
          renderActivity();
          updateComposerPlaceholders();
        }
      }
    } catch (_) {
      // Standalone mode
    }
  }

  let clearingThread = false;
  function runBlocked() {
    return state.running || clearingThread || state.stopRequests > 0 || !!state.windowRequest?.cycle;
  }

  function syncCommandButtons() {
    const blocked = runBlocked();
    const cycling = state.windowRequest?.cycle;
    $("run-btn").disabled = blocked;
    $("bar-run-btn").disabled = blocked;
    $("bar-run-btn").textContent = state.running ? "..." : cycling ? "Wait" : "Run";
    const status = $("bar-target-status");
    const message = cycling ? "Finding apps…" : "";
    if (status.textContent !== message) status.textContent = message;
    $("clear-history-btn").disabled = state.running || clearingThread || state.stopRequests > 0;
  }

  async function clearThread() {
    if (state.running || state.stopRequests || clearingThread || state.pendingConfirm) return;
    retireVoice();
    const reset = $("clear-history-btn");
    const revision = commandRevision;
    clearingThread = true;
    cancelWindowLookup();
    reset.textContent = "Starting…";
    reset.setAttribute("aria-busy", "true");
    syncCommandButtons();
    try {
      const response = await fetch("/api/thread/clear", { method: "POST" });
      if (!response.ok || (await response.json()).ok !== true) throw new Error();
    } catch (_) {
      // A Stop while the reset was pending owns the release warning.
      if (revision !== commandRevision) return;
      const message = "Could not start a new thread. Your conversation is still here.";
      if (state.windowMode === "bar") showBarMessage("thread", message, "Try again", clearThread);
      else showThreadNotice(message, "Try again", clearThread);
      return;
    } finally {
      clearingThread = false;
      reset.textContent = "New thread";
      reset.removeAttribute("aria-busy");
      syncCommandButtons();
    }
    state.thread = [];
    state.history = [];
    recordDiagnostics(null);
    renderActivity();
    updateComposerPlaceholders();
    if (barOwner === "thread") setBarToast(null);
    if (threadNotice) {
      hideNotice();
      $("notice-text").textContent = "";
      $("notice-action").textContent = "";
      $("notice-action").onclick = null;
      threadNotice = false;
    }
    $("live-run-detail").textContent = "";
    $("live-run-steps").replaceChildren();
  }

  function setRunningUi(busy, command) {
    state.running = busy;
    syncCommandButtons();
    $("run-btn").textContent = busy ? "Running..." : "Run";
    if (busy) {
      startLiveRunTracking(command);
    } else {
      stopLiveRunTracking();
    }
    syncBarScope();
  }

  function finishCommandUi() {
    setRunningUi(false);
    // Keep Stop reachable in the pill during execution and make the
    // current answer, permission prompt or failure visible on arrival.
    if (state.windowMode === "pill") setWindowMode("bar");
  }

  async function commitExecution(prompt, target) {
    if (runBlocked() || !settingsReady(prompt)) return;
    const revision = ++commandRevision;
    const missionId = selectedMissionId();
    const modeName = MODE_LABELS[state.mode] || "Background";
    // Optimistically show the user's message in the thread immediately so dialogue feels instant
    state.thread.push({
      role: "user",
      text: prompt,
      actions: [],
      target,
      model_used: null,
      elapsed_ms: null,
      status: null
    });
    renderActivity();
    updateComposerPlaceholders();
    const command = {
      prompt, mode: state.mode, target, mission_id: missionId,
      settings_revision: state.auth.settings_revision,
      progress_id: window.crypto?.randomUUID?.()
    };
    setRunningUi(true, command);

    try {
      const resp = await fetch("/api/execute", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(command)
      });

      const data = await resp.json().catch(() => ({}));
      if (revision !== commandRevision) return;
      finishCommandUi();
      recordDiagnostics(resp.ok ? data : null);

      if (Array.isArray(data.thread)) {
        state.thread = data.thread;
      }

      if (!resp.ok) {
        if (settingsConflict(data, command.settings_revision)) {
          const field = $(state.windowMode === "bar" ? "bar-input" : "composer-input");
          // The picker can finish changing while a previous request is in flight.
          // Keep a rejected turn in its own context, never in another app's draft.
          if (!field.value && sameCommandScope(command.target, command.mode, command.mission_id)) {
            noteDraftEdit();
            field.value = prompt;
          }
        }
        const errMsg = data.error || "Command failed";
        if (!Array.isArray(data.thread)) {
          state.thread.push({
            role: "assistant",
            text: errMsg,
            actions: [],
            target,
            model_used: null,
            elapsed_ms: null,
            status: "error"
          });
        }
        renderActivity();
        updateComposerPlaceholders();
        if (data.guards) {
          if (!state.auth) state.auth = {};
          state.auth.guards = data.guards;
          renderGuardControls();
        }
        if (data.needs_permission === "screen") {
          showScreenPermission(errMsg);
        } else if (data.guard_paused) {
          const is50 = data.guards && data.guards.budget_gate_status === "paused_50_percent";
          const actionLabel = is50 ? "Continue" : "Settings";
          const actionHandler = is50
            ? () => { acknowledgeBudgetCheckpoint(); }
            : () => {
                if (state.windowMode === "bar") setWindowMode("full");
                switchView("settings");
              };
          if (state.windowMode === "bar") {
            showBarMessage("thread", errMsg, actionLabel, actionHandler);
          } else {
            showThreadNotice(errMsg, actionLabel, actionHandler);
          }
        } else if (state.windowMode === "bar") {
          showBarMessage("thread", errMsg, "Settings", () => {
            setWindowMode("full");
            switchView("models");
          });
        } else {
          showThreadNotice(errMsg, "Open Models", () => switchView("models"));
        }
        addActivity(prompt, `${target} · Error`);
        return;
      }

      const elapsed = Number.isFinite(data.elapsed_ms) && data.elapsed_ms >= 0
        ? formatCommandTiming(data.elapsed_ms, data.timing_kind) : null;
      const summary = data.summary || prompt;
      const permNeeded = data.needs_permission;
      const unverified = data.plan_status === "unverified";
      const actions = !unverified && Array.isArray(data.dsl_plan) ? data.dsl_plan : [];
      const planStatus = isPlanOnly(data.plan_status) ? data.plan_status : null;
      const permissionStatus = data.executed_live === true && !planStatus
        ? "permission-after-action" : "permission";

      if (!Array.isArray(data.thread)) {
        state.thread.push({
          role: "assistant",
          text: summary,
          actions,
          target,
          model_used: data.model_used || null,
          elapsed_ms: typeof data.elapsed_ms === "number" ? data.elapsed_ms : null,
          status: permNeeded ? permissionStatus :
            unverified ? "unverified" : planStatus || data.timing_kind || "done"
        });
      }
      renderActivity();
      updateComposerPlaceholders();

      if (data.mission) {
        invalidateMissionRequests();
        state.dismissedMissionId = null;
        assignMission(data.mission);
        renderMissionUi();
        scheduleMissionPolling();
        const event = data.timing_kind === "mission-resumed" ? "Task resumed" : "Task started";
        addActivity(prompt, [target, elapsed || event].join(" · "));
        return;
      }

      if (permNeeded === "accessibility") {
        if (state.windowMode === "bar") {
          showBarMessage("thread", summary, "Grant Accessibility", () => openMacPrivacyPane("accessibility"));
        } else {
          showThreadNotice(summary, "Open Accessibility Settings", () => openMacPrivacyPane("accessibility"));
        }
      } else if (permNeeded === "screen") {
        showScreenPermission(summary);
      } else if (state.windowMode === "bar") {
        const readableActs = actions.map(line => formatDslActionHuman(line, !!planStatus)).filter(Boolean);
        const drawerText = readableActs.length > 0
          ? `${summary}\n\n${planStatus ? "Plan ·" : "Actions:"} ${readableActs.join(" · ")}`
          : summary;
        const barMeta = [data.model_used, elapsed].filter(Boolean).join(" · ");
        showBarMessage("thread",
          drawerText,
          "New thread",
          () => clearThread(),
          barMeta,
          "Full view",
          () => setWindowMode("full"),
          "Slipstream"
        );
      }

      const metaParts = [target, modeName];
      if (data.model_used) metaParts.push(data.model_used);
      if (elapsed) metaParts.push(elapsed);
      addActivity(summary, metaParts.join(" · "));
    } catch (_) {
      if (revision !== commandRevision) return;
      finishCommandUi();
      recordDiagnostics(null);
      const offlineMsg = "Slipstream engine isn't connected to this tab — use the native Slipstream app window.";
      state.thread.push({
        role: "assistant",
        text: offlineMsg,
        actions: [],
        target,
        model_used: null,
        elapsed_ms: null,
        status: "error"
      });
      renderActivity();
      updateComposerPlaceholders();
      if (state.windowMode === "bar") {
        showBarMessage("thread", offlineMsg);
      } else {
        showThreadNotice(offlineMsg);
      }
      addActivity(prompt, `${target} · Disconnected`);
    }
  }

  function showScreenPermission(message) {
    const open = () => openMacPrivacyPane("screen");
    if (state.windowMode === "bar") {
      showBarMessage("thread", message, "Open Screen Recording", open);
    } else {
      showThreadNotice(message, "Open Screen Recording", open);
    }
  }

  function makeThreadRow(turn, showReply) {
    const isUser = turn.role === "user";
    const speaker = isUser ? "You" : "Slipstream";
    const metaParts = [];
    if (isUser && turn.target) metaParts.push(turn.target);
    if (!isUser && turn.model_used) metaParts.push(turn.model_used);
    if (!isUser && Number.isFinite(turn.elapsed_ms) && turn.elapsed_ms >= 0) {
      metaParts.push(formatCommandTiming(turn.elapsed_ms, turn.status));
    }
    const planned = isPlanOnly(turn.status);
    const readableActions = !isUser && turn.status !== "unverified" && Array.isArray(turn.actions)
      ? turn.actions.map(line => formatDslActionHuman(line, planned)).filter(Boolean)
      : [];
    const planLabel = planned ? '<span class="thread-meta">Plan</span>' : "";
    const actionsHtml = readableActions.length > 0
      ? `<div class="thread-actions-row">${planLabel}${readableActions.map((a) => `<span class="thread-action-chip">${escapeHtml(a)}</span>`).join("")}</div>`
      : "";
    const statusClass = turn.status ? `status-${escapeHtml(turn.status)}` : "";
    const footHtml = showReply
      ? `<div class="thread-turn-foot"><button type="button" class="text-link thread-followup-btn">Reply</button></div>`
      : "";
    const template = document.createElement("template");
    template.innerHTML = `
      <li class="thread-turn role-${isUser ? "user" : "assistant"} ${statusClass}">
        <div class="thread-turn-head">
          <span class="thread-speaker">${speaker}</span>
          <span class="thread-meta">${escapeHtml(metaParts.join(" · "))}</span>
        </div>
        <div class="thread-body">${escapeHtml(turn.text || "")}</div>
        ${actionsHtml}
        ${footHtml}
      </li>`;
    const row = template.content.firstElementChild;
    row.querySelector(".thread-followup-btn")?.addEventListener("click", () => {
      $("composer-input")?.focus();
    });
    return row;
  }

  // Keep each key off the page. Dropping a row also releases its key.
  const turnKeys = new WeakMap();

  function renderThread(list) {
    const available = new Map();
    for (const row of list.children) {
      const key = turnKeys.get(row);
      if (!available.has(key)) available.set(key, []);
      available.get(key).push(row);
    }

    const rows = state.thread.map((turn, idx) => {
      const showReply = turn.role !== "user" && idx === state.thread.length - 1;
      const key = JSON.stringify([turn, showReply]);
      // Replies can repeat. Consume one node per identical turn in order.
      const row = available.get(key)?.shift() || makeThreadRow(turn, showReply);
      turnKeys.set(row, key);
      if (row.dataset.idx !== String(idx)) row.dataset.idx = String(idx);
      return row;
    });

    // The server trims the oldest messages. Avoid re-laying out the entire
    // conversation on every append, correction or change to the last reply.
    for (const unused of available.values()) {
      for (const row of unused) row.remove();
    }
    rows.forEach((row, idx) => {
      const current = list.children[idx];
      if (row !== current) list.insertBefore(row, current || null);
    });
  }

  function renderActivity() {
    // Compact modes keep the conversation in state and draw it on expansion.
    if (state.windowMode !== "full") return;
    const list = $("activity-list");
    const clearBtn = $("clear-history-btn");
    if (!state.thread.length && !state.history.length) {
      clearBtn.classList.add("hidden");
      list.innerHTML = `<li class="empty-state">Commands and follow-up dialogue appear here.</li>`;
      return;
    }
    clearBtn.classList.remove("hidden");

    if (state.thread.length > 0) {
      renderThread(list);
      return;
    }

    list.innerHTML = state.history
      .map(
        (item, idx) => `
        <li class="activity-row ${state.keyboardNavActive && idx === state.selectedRow ? "kb-selected" : ""}" data-idx="${idx}">
          <span class="activity-text">${escapeHtml(item.text)}</span>
          <span class="activity-meta">${escapeHtml(item.meta)}</span>
        </li>`
      )
      .join("");

    list.querySelectorAll(".activity-row").forEach((row) => {
      row.addEventListener("click", () => {
        const item = state.history[Number(row.dataset.idx)];
        if (item) populateCommand(item.text);
      });
    });
  }

  function buildCustomModelPickerHtml(pickerId, providerKey, currentModelId) {
    const catalog = state.catalogByProvider[providerKey] || CURATED_PROVIDER_MODELS[providerKey] || [];
    const choices = providerKey === "local"
      ? [{ id: "", label: "Automatic", note: "Choose at run time" }, ...catalog]
      : catalog;
    const activeChoice = choices.find((c) => c.id === currentModelId) || {
      id: currentModelId,
      label: currentModelId,
      note: "Selected model"
    };

    const pickerNote = (choice) => {
      if (providerKey === "local" && choice.id && choice.label === "Automatic") return "Explicit model ID";
      if (choice.live_verified === true && providerKey !== "local") return "Listed by provider";
      return choice.note || "Preset";
    };

    const itemsHtml = choices
      .map(
        (c) => `
        <button type="button" class="model-picker-item ${c.id === currentModelId ? "selected" : ""}" role="option" aria-selected="${c.id === currentModelId}" data-model-id="${escapeHtml(c.id)}">
          <span class="model-item-left">
            <span class="model-item-name">${escapeHtml(c.label)}</span>
            ${c.id && c.label !== c.id ? `<span class="model-item-id">${escapeHtml(c.id)}</span>` : ""}
          </span>
          <span class="model-item-note">${escapeHtml(pickerNote(c))}</span>
        </button>`
      )
      .join("");

    return `
      <div class="model-picker-wrap">
        <button type="button" id="${pickerId}-btn" class="model-picker-btn" aria-haspopup="listbox" aria-expanded="false">
          <span class="model-picker-main">
            <span class="model-picker-title">${escapeHtml(activeChoice.label)}</span>
            <span class="model-picker-sub">${escapeHtml(pickerNote(activeChoice))}</span>
          </span>
          <svg width="12" height="12" viewBox="0 0 12 12" fill="none" aria-hidden="true">
            <path d="M3 4.5L6 7.5L9 4.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
          </svg>
        </button>
        <div id="${pickerId}-menu" class="model-picker-menu hidden" role="listbox" aria-label="Select model">
          ${itemsHtml}
          <button type="button" class="model-picker-item" role="option" aria-selected="false" data-model-id="__custom__">
            <span class="model-item-left">
              <span class="model-item-name">Other model ID...</span>
            </span>
            <span class="model-item-note">Enter custom slug</span>
          </button>
        </div>
      </div>
      ${
        state.showCustomModelInput
          ? `<div class="input-row" style="margin-top:6px;">
               <input id="${pickerId}-custom-input" class="clean-input" type="text" value="${escapeHtml(currentModelId)}" placeholder="Enter exact model ID..." />
               <button type="button" id="${pickerId}-custom-save" class="ghost-btn">Use model</button>
             </div>`
          : ""
      }`;
  }

  function renderConnTestHtml(envelopeKey) {
    const t = state.connTest;
    const isThis = t.envelope === envelopeKey;
    const disabled = t.pending || state.connectionWrites.has(envelopeKey);
    const resultHtml = isThis && t.message
      ? `<div class="conn-test-result ${t.ok === true ? "ok" : t.ok === false ? "err" : ""}">
           <span>${escapeHtml(t.message)}</span>
           ${t.hint ? `<span class="conn-test-hint">${escapeHtml(t.hint)}</span>` : ""}
         </div>`
      : "";
    return `
      <div class="conn-test-row">
        <button type="button" id="test-conn-btn-${envelopeKey}" class="ghost-btn test-conn-btn" data-test-envelope="${envelopeKey}" ${disabled ? "disabled" : ""}>
          ${isThis && t.pending ? "Testing..." : "Test connection"}
        </button>
        ${resultHtml}
      </div>`;
  }

  function renderLocalSubpanel() {
    const curLocalUrl = state.auth.local_server_url || "";
    const curLocalModel = state.auth.local_model || "";
    const discovered = state.catalogByProvider.local || [];
    const presetsHtml = LOCAL_RUNTIME_PRESETS.map((p) => {
      const active = p.url === curLocalUrl;
      return `<button type="button" class="preset-chip ${active ? "active" : ""}" data-local-preset="${escapeHtml(p.url)}">${escapeHtml(p.label)}</button>`;
    }).join("");

    return `
      <div class="inline-config" onclick="event.stopPropagation()">
        <div class="field-group">
          <div class="field-header">
            <span class="field-label">Local runtime (loopback only)</span>
            <button type="button" id="scan-local-btn" class="text-link">${curLocalUrl ? "Scan this server" : "Scan local servers"}</button>
          </div>
          <div class="preset-chips" role="group" aria-label="Local runtime presets">${presetsHtml}</div>
          <div class="input-row">
            <input id="local-url-input" class="clean-input" type="url" aria-label="Local server URL" ${curLocalUrl ? 'aria-describedby="local-url-hint"' : ""} value="${escapeHtml(curLocalUrl)}" placeholder="Auto-detect Ollama, LM Studio, llama.cpp, vLLM, Jan" />
            <button type="button" id="save-local-btn" class="primary-btn">Save</button>
          </div>
          ${curLocalUrl ? '<span id="local-url-hint" class="setting-desc">Clear the URL and save to scan all local servers.</span>' : ""}
        </div>
        <div class="field-group">
          <span class="field-label">Model${discovered.length ? ` (${discovered.length} detected)` : ""}</span>
          ${buildCustomModelPickerHtml("local-model-picker", "local", curLocalModel)}
        </div>
        ${renderConnTestHtml("local")}
      </div>`;
  }

  function renderRemoteSubpanel() {
    const tokenHint = state.auth.remote_token_hint;
    const curRemoteModel = state.auth.remote_model || "qwen3-vl-8b";
    return `
      <div class="inline-config" onclick="event.stopPropagation()">
        <div class="field-group">
          <label for="server-url-input" class="field-label">Server address</label>
          <input id="server-url-input" class="clean-input" type="url" value="${escapeHtml(state.auth.remote_server_url)}" placeholder="http://your-gpu-host:8000/v1" />
        </div>
        <div class="field-group">
          <span class="field-label">Model</span>
          ${buildCustomModelPickerHtml("remote-model-picker", "remote", curRemoteModel)}
        </div>
        <div class="field-group">
          <div class="field-header">
            <label for="server-token-input" class="field-label">Access token (optional)</label>
            ${tokenHint ? `<span class="saved-badge">Saved (${escapeHtml(tokenHint)})</span>` : ""}
          </div>
          <div class="input-row">
            <input id="server-token-input" class="clean-input" type="password" autocomplete="off" placeholder="${tokenHint ? "Enter new token to replace..." : "Bearer token (if required)"}" />
            <button type="button" id="save-server-btn" class="primary-btn">Save</button>
            ${tokenHint ? `<button type="button" id="clear-server-token-btn" class="ghost-btn">Remove token</button>` : ""}
          </div>
        </div>
        ${renderConnTestHtml("remote")}
      </div>`;
  }

  function renderSubscriptionSubpanel() {
    const { codex_cli_available: installed, codex_selected: selected } = state.auth;
    const account = installed ? (selected
      ? "Slipstream checks your account before each request."
      : "Sign in to ChatGPT in Codex, then connect here.")
      : "Install Codex or the Codex CLI, then sign in to ChatGPT.";
    return `
      <div class="inline-config" onclick="event.stopPropagation()">
        <div class="account-row">
          <div class="account-info">
            <span class="account-title">${selected && installed ? "Codex selected" : "ChatGPT account"}</span>
            <span class="account-status">${account}</span>
          </div>
          <div class="account-buttons">
            ${selected
              ? '<button type="button" id="chatgpt-disconnect-btn" class="ghost-btn">Disconnect</button>'
              : `<button type="button" id="chatgpt-codex-btn" class="primary-btn" ${installed ? "" : "disabled"}>Use Codex</button>`}
          </div>
        </div>
      </div>`;
  }

  function renderCloudApiKeySubpanel() {
    const prov = state.auth.active_provider || "openai";
    const meta = PROVIDER_DEFAULTS[prov] || PROVIDER_DEFAULTS.openai;
    const savedHint = state.auth.saved_keys ? state.auth.saved_keys[prov] : null;
    const curModel = (state.auth.provider_models && state.auth.provider_models[prov]) || state.auth.active_model || meta.model;

    const tabsHtml = Object.keys(PROVIDER_DEFAULTS)
      .map(
        (k) => `<button type="button" class="prov-tab ${k === prov ? "active" : ""}" data-prov="${k}">${escapeHtml(PROVIDER_DEFAULTS[k].label)}</button>`
      )
      .join("");

    return `
      <div class="inline-config" onclick="event.stopPropagation()">
        <div class="provider-tabs" role="tablist" aria-label="API Provider">${tabsHtml}</div>

        <div class="field-group">
          <span class="field-label">Model</span>
          ${buildCustomModelPickerHtml("cloud-model-picker", prov, curModel)}
        </div>

        <div class="field-group">
          <div class="field-header">
            <label for="api-key-input" class="field-label">${escapeHtml(meta.label)} API key</label>
            ${savedHint && state.editingApiKeyProvider !== prov ? `<span class="saved-badge">✓ Saved</span>` : ""}
          </div>
          ${
            savedHint && state.editingApiKeyProvider !== prov
              ? `<div class="saved-key-row">
                   <span class="saved-key-mask">${escapeHtml(savedHint)}</span>
                   <div class="saved-key-actions">
                     <button type="button" id="replace-api-key-btn" class="ghost-btn">Replace key</button>
                     ${!String(savedHint).startsWith("From ") ? `<button type="button" id="clear-api-key-btn" class="ghost-btn">Remove</button>` : ""}
                   </div>
                 </div>`
              : `<div class="input-row">
                   <input id="api-key-input" class="clean-input" type="password" autocomplete="off" placeholder="${escapeHtml(meta.placeholder)}" />
                   <button type="button" id="save-api-key-btn" class="primary-btn">Save key</button>
                   ${savedHint ? `<button type="button" id="cancel-replace-key-btn" class="ghost-btn">Cancel</button>` : ""}
                 </div>`
          }
        </div>

        ${
          prov === "custom"
            ? `<div class="field-group">
                 <label for="api-baseurl-input" class="field-label">OpenAI-compatible base URL</label>
                 <div class="preset-chips" role="group" aria-label="API provider presets">
                   ${CUSTOM_API_PRESETS.map((p) => `<button type="button" class="preset-chip ${state.auth.custom_base_url === p.url ? "active" : ""}" data-custom-preset="${escapeHtml(p.url)}">${escapeHtml(p.label)}</button>`).join("")}
                 </div>
                 <div class="input-row">
                   <input id="api-baseurl-input" class="clean-input" type="url" value="${escapeHtml(state.auth.custom_base_url)}" placeholder="https://openrouter.ai/api/v1" />
                   <button type="button" id="save-baseurl-btn" class="ghost-btn">Save URL</button>
                 </div>
               </div>`
            : ""
        }
        ${renderConnTestHtml("cloud")}
      </div>`;
  }

  // Keep only the most recent explicit test per route for this window.
  // A provider may report an alias or omit the resolved model ID.
  function renderConnectionResults() {
    const body = $("connection-results");
    body.replaceChildren();
    for (const route of MODELS) {
      const row = body.insertRow();
      const name = document.createElement("th");
      name.scope = "row";
      name.textContent = route.name;
      const detail = document.createElement("span");
      detail.className = "detail";
      detail.textContent = route.destination + " · " + route.cost;
      name.append(detail);
      row.append(name);
      const result = row.insertCell();
      result.className = "num";
      result.dataset.route = route.id;
      const last = state.lastConnections.get(route.id);
      if (!last) {
        result.textContent = route.id === "subscription" ? "No test available" : "Not tested";
      } else if (last.pending) {
        result.textContent = "Testing…";
      } else if (!last.ok) {
        result.textContent = "Test failed";
      } else {
        result.textContent = last.ms === 0 ? "<1 ms" : formatLatency(last.ms);
        const model = document.createElement("span");
        model.className = "detail";
        model.textContent = last.model;
        result.append(model);
      }
    }
  }

  function renderModels() {
    renderConnectionResults();
    const container = $("models-list");
    container.innerHTML = MODELS.map((m) => {
      const selected = m.id === state.modelId;
      let subpanel = "";
      if (selected && m.id === "local") subpanel = renderLocalSubpanel();
      else if (selected && m.id === "remote") subpanel = renderRemoteSubpanel();
      else if (selected && m.id === "subscription") subpanel = renderSubscriptionSubpanel();
      else if (selected && m.id === "cloud") subpanel = renderCloudApiKeySubpanel();

      return `
        <div class="model-option ${selected ? "selected" : ""}" role="radio" aria-checked="${selected}" tabindex="0" data-model="${m.id}">
          <span class="radio-mark" aria-hidden="true"></span>
          <div class="model-body">
            <div class="model-top">
              <span class="model-name">${escapeHtml(m.name)}</span>
              <span class="model-cost">${escapeHtml(m.cost)}</span>
            </div>
            <p class="model-summary">${escapeHtml(m.summary)}</p>
            ${subpanel}
          </div>
        </div>`;
    }).join("");

    container.querySelectorAll(".model-option").forEach((el) => {
      el.addEventListener("click", (e) => {
        if (e.target.closest(".inline-config")) return;
        if (state.modelId !== el.dataset.model || !state.modelConfirmed || state.modelWrites) {
          selectEnvelope(el.dataset.model);
        }
      });
      el.addEventListener("keydown", (e) => {
        if ((e.key === "Enter" || e.key === " ") && e.target === el) {
          e.preventDefault();
          selectEnvelope(el.dataset.model);
        }
      });
    });

    wireModelSubpanelHandlers();
  }

  function bindModelPickerDropdown(pickerId, providerKey, envelopeKey) {
    const btn = $(`${pickerId}-btn`);
    const menu = $(`${pickerId}-menu`);
    if (!btn || !menu) return;

    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      const wasHidden = menu.classList.contains("hidden");
      closeAllPickers();
      if (wasHidden) {
        menu.classList.remove("hidden");
        btn.setAttribute("aria-expanded", "true");
      }
    });

    menu.querySelectorAll(".model-picker-item").forEach((item) => {
      item.addEventListener("click", (e) => {
        e.stopPropagation();
        const chosenId = item.dataset.modelId;
        closeAllPickers();
        if (chosenId === "__custom__") {
          state.showCustomModelInput = true;
          renderModels();
          const ci = $(`${pickerId}-custom-input`);
          if (ci) ci.focus();
          return;
        }
        state.showCustomModelInput = false;
        persistModelSelection({
          envelope: envelopeKey,
          provider: providerKey,
          model: chosenId
        });
      });
    });

    const customSave = $(`${pickerId}-custom-save`);
    if (customSave) {
      customSave.addEventListener("click", () => {
        const val = ($(`${pickerId}-custom-input`).value || "").trim();
        if (val) {
          state.showCustomModelInput = false;
          persistModelSelection({
            envelope: envelopeKey,
            provider: providerKey,
            model: val
          });
        }
      });
    }
  }

  function wireModelSubpanelHandlers() {
    bindModelPickerDropdown("local-model-picker", "local", "local");
    bindModelPickerDropdown("cloud-model-picker", state.auth.active_provider || "openai", "cloud");
    bindModelPickerDropdown("remote-model-picker", "remote", "remote");

    // 0. Local server & presets
    document.querySelectorAll("[data-local-preset]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const url = btn.dataset.localPreset || "";
        const inp = $("local-url-input");
        if (inp) inp.value = url;
        const data = await saveModelSetting("local", { server_url: url });
        if (data) {
          renderModels();
          fetchSelectedCatalog();
        }
      });
    });

    const scanLocalBtn = $("scan-local-btn");
    if (scanLocalBtn) {
      scanLocalBtn.addEventListener("click", async () => {
        if (!settingsReady()) return;
        const label = scanLocalBtn.textContent;
        scanLocalBtn.textContent = "Scanning...";
        await fetchLiveModelsForProvider("local");
        scanLocalBtn.textContent = label;
      });
    }

    const saveLocalBtn = $("save-local-btn");
    if (saveLocalBtn) {
      saveLocalBtn.addEventListener("click", async () => {
        const urlVal = ($("local-url-input").value || "").trim();
        const data = await saveModelSetting("local", { server_url: urlVal });
        if (data) {
          updateTopStatusBadge();
          renderModels();
          fetchSelectedCatalog();
          showNotice("Saved local runtime settings.");
        }
      });
    }

    // Custom OpenAI-compatible presets
    document.querySelectorAll("[data-custom-preset]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const url = btn.dataset.customPreset || "";
        const inp = $("api-baseurl-input");
        if (inp) inp.value = url;
        persistModelSelection({
          envelope: "cloud",
          provider: "custom",
          custom_base_url: url
        });
      });
    });

    // Live connection test button (Local / Remote / Cloud)
    document.querySelectorAll("#models-list .test-conn-btn[data-test-envelope]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const env = btn.dataset.testEnvelope;
        if (state.connectionWrites.has(env) || !settingsReady()) return;
        const provider = env === "cloud" ? state.auth.active_provider : env;
        const endpoint = connectionEndpoint(env, provider);
        const revision = state.settingsRevision;
        const request = { pending: true, envelope: env, ok: null, message: "Testing connection...", hint: "" };
        state.connTest = request;
        state.lastConnections.set(env, request);
        renderModels();
        let result;
        try {
          const sent = state.auth.settings_revision;
          const resp = await fetch("/api/credentials/test", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ envelope: env, provider, settings_revision: sent })
          });
          const data = await resp.json();
          if (state.lastConnections.get(env) !== request) return;
          if (revision === state.settingsRevision && settingsConflict(data, sent)) {
            showNotice(data.error);
            renderModels();
            return;
          }
          const matches = data.envelope === env && data.provider === provider &&
            (endpoint === null || (data.endpoint === endpoint && endpoint === connectionEndpoint(env, provider)));
          const ok = resp.ok && data.ok === true && matches &&
            typeof data.model === "string" && data.model.trim().length > 0 &&
            Number.isSafeInteger(data.latency_ms) && data.latency_ms >= 0;
          result = {
            pending: false,
            envelope: env,
            ok,
            model: ok ? data.model : "",
            ms: ok ? data.latency_ms : null,
            message: ok ? data.message || "Connected" :
              (matches && data.ok === false && data.message) || "Could not verify the connection test.",
            hint: matches ? data.hint || "" : ""
          };
        } catch (_) {
          result = { pending: false, envelope: env, ok: false, message: "Could not reach Slipstream engine.", hint: "" };
        }
        // Switching routes and starting a newer test supersedes this response.
        if (state.lastConnections.get(env) !== request) return;
        state.lastConnections.set(env, { ok: result.ok, model: result.model, ms: result.ms });
        if (state.connTest === request) {
          state.connTest = result;
          renderModels();
        } else {
          renderConnectionResults();
        }
      });
    });

    // 1. Remote server
    const saveServerBtn = $("save-server-btn");
    if (saveServerBtn) {
      saveServerBtn.addEventListener("click", async () => {
        const urlVal = ($("server-url-input").value || "").trim();
        const tokVal = ($("server-token-input").value || "").trim();
        try {
          const data = await saveModelSetting("remote", {
            server_url: urlVal,
            model: state.auth.remote_model,
            bearer_token: tokVal || null,
            clear_token: false
          });
          if (data) {
            updateTopStatusBadge();
            renderModels();
            fetchSelectedCatalog();
            showNotice(
              data.wiped_previous_token
                ? "Saved new server address and cleared previous token for safety."
                : "Saved remote server settings."
            );
          }
        } catch (_) {}
      });
    }

    const clearServerTokBtn = $("clear-server-token-btn");
    if (clearServerTokBtn) {
      clearServerTokBtn.addEventListener("click", async () => {
        const data = await saveModelSetting("remote", {
          server_url: state.auth.remote_server_url,
          model: state.auth.remote_model,
          bearer_token: null,
          clear_token: true
        });
        if (data) {
          renderModels();
        }
      });
    }

    const accountBtn = $("chatgpt-codex-btn") || $("chatgpt-disconnect-btn");
    if (accountBtn) {
      accountBtn.addEventListener("click", async () => {
        const method = accountBtn.id === "chatgpt-codex-btn" ? "codex" : "disconnect";
        accountBtn.disabled = true;
        accountBtn.textContent = method === "codex" ? "Checking…" : "Disconnecting…";
        await saveModelSetting("subscription", { method });
        renderModels();
      });
    }

    // 3. Cloud API Provider Tabs & Key Save (Non-Destructive!)
    document.querySelectorAll("#models-list .prov-tab[data-prov]").forEach((tab) => {
      tab.addEventListener("click", () => {
        const nextProv = tab.dataset.prov;
        state.showCustomModelInput = false;
        state.editingApiKeyProvider = null;
        persistModelSelection({
          envelope: "cloud",
          provider: nextProv
        });
      });
    });

    const replaceKeyBtn = $("replace-api-key-btn");
    if (replaceKeyBtn) {
      replaceKeyBtn.addEventListener("click", () => {
        state.editingApiKeyProvider = state.auth.active_provider;
        renderModels();
        const inp = $("api-key-input");
        if (inp) inp.focus();
      });
    }

    const cancelReplaceBtn = $("cancel-replace-key-btn");
    if (cancelReplaceBtn) {
      cancelReplaceBtn.addEventListener("click", () => {
        state.editingApiKeyProvider = null;
        renderModels();
      });
    }

    const saveKeyBtn = $("save-api-key-btn");
    if (saveKeyBtn) {
      saveKeyBtn.addEventListener("click", async () => {
        const keyVal = ($("api-key-input").value || "").trim();
        if (!keyVal) return;
        const baseInput = $("api-baseurl-input");
        const baseVal = baseInput ? (baseInput.value || "").trim() : state.auth.custom_base_url;
        const data = await saveModelSetting("api-key", {
          provider: state.auth.active_provider,
          model: state.auth.active_model,
          base_url: baseVal,
          api_key: keyVal,
          clear: false
        });
        if (data) {
          state.editingApiKeyProvider = null;
          updateTopStatusBadge();
          renderModels();
          fetchSelectedCatalog();
        }
      });
    }

    const saveBaseBtn = $("save-baseurl-btn");
    if (saveBaseBtn) {
      saveBaseBtn.addEventListener("click", () => {
        const baseVal = ($("api-baseurl-input").value || "").trim();
        persistModelSelection({
          envelope: "cloud",
          provider: "custom",
          custom_base_url: baseVal
        });
      });
    }

    const clearKeyBtn = $("clear-api-key-btn");
    if (clearKeyBtn) {
      clearKeyBtn.addEventListener("click", async () => {
        const data = await saveModelSetting("api-key", {
          provider: state.auth.active_provider,
          clear: true
        });
        if (data) {
          updateTopStatusBadge();
          renderModels();
        }
      });
    }
  }

  function formatCommandTiming(ms, kind) {
    const value = ms === 0 ? "<1 ms" : formatLatency(ms);
    if (kind === "mission-started") return "Started in " + value;
    if (kind === "mission-resumed") return "Resumed in " + value;
    return value;
  }

  function recordDiagnostics(data) {
    // Retain only numeric measurements. Never store a command, reply or
    // application name in the diagnostics view.
    const rows = [];
    const measured = ms => Number.isFinite(ms) && ms >= 0;
    if (measured(data?.elapsed_ms)) {
      const label = data.timing_kind === "mission-started" ? "Task start"
        : data.timing_kind === "mission-resumed" ? "Task resume" : "Engine response";
      rows.push([label, data.elapsed_ms === 0 ? "<1 ms" : formatLatency(data.elapsed_ms)]);
      if (!data.mission && data.executed_live === true && data.telemetry) {
        for (const [key, stage] of [
          ["submit_to_first_action_ms", "Request to first input"],
          ["first_action_dispatch_ms", "Ready to first input"],
          ["injected_to_completed_ms", "First input call"]
        ]) {
          const ms = data.telemetry[key];
          if (measured(ms)) rows.push([stage, ms < 0.01 ? "<0.01 ms" : formatLatency(Number(ms.toFixed(2)))]);
        }
      }
    }
    state.diagnostics = rows;
    // Avoid building hidden table rows on each command-bar submission.
    if ($("system-diagnostics").open || !rows.length) renderDiagnostics();
  }

  function renderDiagnostics() {
    const body = $("diag-tbody");
    body.replaceChildren();
    const empty = !state.diagnostics.length;
    $("diag-empty").hidden = !empty;
    $("diag-table").hidden = empty;
    $("diag-note").hidden = empty;
    for (const [label, value] of state.diagnostics) {
      const row = body.insertRow();
      row.insertCell().textContent = label;
      const timing = row.insertCell();
      timing.className = "num";
      timing.textContent = value;
    }
  }

  // Command Palette (⌘K)
  function filteredCommands(query) {
    const q = (query || "").trim().toLowerCase();
    return COMMANDS.filter((c) => !q || c.label.toLowerCase().includes(q)).sort(
      (a, b) => (state.frecency[b.id] || 0) - (state.frecency[a.id] || 0)
    );
  }

  function openPalette() {
    retireVoice();
    if (state.windowMode !== "full") setWindowMode("full");
    $("palette-backdrop").classList.remove("hidden");
    const input = $("palette-input");
    input.value = "";
    state.paletteIndex = 0;
    renderPalette();
    input.focus();
  }

  function closePalette() {
    $("palette-backdrop").classList.add("hidden");
  }

  function renderPalette() {
    const items = filteredCommands($("palette-input").value);
    if (state.paletteIndex >= items.length) state.paletteIndex = 0;
    const list = $("palette-list");
    list.innerHTML = items
      .map(
        (c, idx) => `
        <button type="button" class="palette-item ${idx === state.paletteIndex ? "focused" : ""}" data-cmd="${c.id}">
          <span>${escapeHtml(c.label)}</span>
          <span class="palette-shortcut">${escapeHtml(c.shortcut)}</span>
        </button>`
      )
      .join("");

    list.querySelectorAll(".palette-item").forEach((btn) => {
      btn.addEventListener("click", () => {
        const cmd = COMMANDS.find((c) => c.id === btn.dataset.cmd);
        if (cmd) {
          state.frecency[cmd.id] = (state.frecency[cmd.id] || 0) + 1;
          closePalette();
          cmd.run();
        }
      });
    });
  }

  function init() {
    // External MCP setup is independent of the main model selection.
    const copyMcp = $("copy-mcp-btn");
    copyMcp.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(state.auth.claude_mcp_command);
        copyMcp.textContent = "Copied";
        setTimeout(() => { copyMcp.textContent = "Copy MCP setup"; }, 1600);
      } catch (_) {
        showNotice("Could not copy. Register slipstream mcp as a stdio server in Claude Code.");
      }
    });
    setMode(state.mode);
    setTarget(state.target);
    renderTargetMenu();
    renderActivity();
    renderModels();
    renderDecisionModelCard();
    renderRealtimeGpuCard();
    renderRealtimeGpuSwitchPills();
    $("system-diagnostics").addEventListener("toggle", renderDiagnostics);
    renderDiagnostics();
    setWindowMode(state.windowMode);
    const initialView = urlParams.get("view");
    if (["home", "models", "settings"].includes(initialView)) {
      switchView(initialView);
    }
    loadAuthStatus();
    loadThread();
    refreshOpenDesktopWindows();
    fetchMissionStatus();

    document.addEventListener("pointermove", () => {
      if (state.keyboardNavActive) {
        state.keyboardNavActive = false;
        renderActivity();
      }
    });

    // Navigation & Window Modes
    document.querySelectorAll(".nav-link, .mobile-tab").forEach((btn) => {
      btn.addEventListener("click", () => switchView(btn.dataset.view));
    });
    $("privacy-status-btn").addEventListener("click", () => switchView("models"));
    $("collapse-bar-btn").addEventListener("click", () => setWindowMode("bar"));
    $("win-full-btn").addEventListener("click", () => setWindowMode("full"));
    $("win-bar-btn").addEventListener("click", () => setWindowMode("bar"));
    $("win-pill-btn").addEventListener("click", () => setWindowMode("pill"));

    $("bar-gpu-btn")?.addEventListener("click", () => toggleRealtimeGpu(true));
    $("composer-gpu-btn")?.addEventListener("click", () => toggleRealtimeGpu(true));

    // Permission Quick-Openers
    $("open-screen-perm-btn").addEventListener("click", () => openMacPrivacyPane("screen"));
    $("open-ax-perm-btn").addEventListener("click", () => openMacPrivacyPane("accessibility"));

    // Compact Bar & Voice Pill Controls
    const barCopyBtn = $("bar-toast-copy");
    if (barCopyBtn) {
      barCopyBtn.addEventListener("click", async () => {
        if (!state.lastBarAnswerText) return;
        try {
          await navigator.clipboard.writeText(state.lastBarAnswerText);
          barCopyBtn.textContent = "Copied";
          setTimeout(() => { barCopyBtn.textContent = "Copy"; }, 1400);
        } catch (_) {}
      });
    }
    const barCloseBtn = $("bar-toast-close");
    if (barCloseBtn) {
      barCloseBtn.addEventListener("click", dismissBarNotice);
    }
    $("composer-input").addEventListener("input", noteDraftEdit);
    $("bar-input").addEventListener("input", () => {
      noteDraftEdit();
      if (!state.running) dismissBarNotice();
    });
    $("bar-form").addEventListener("submit", (e) => {
      e.preventDefault();
      if (runBlocked()) return;
      const input = $("bar-input");
      const val = input.value;
      input.value = "";
      runInstruction(val);
    });
    $("bar-target-btn").addEventListener("click", () => {
      if (state.windowMode !== "bar" || state.pendingConfirm || state.stopRequests || clearingThread) return;
      void refreshOpenDesktopWindows("cycle");
    });
    $("bar-to-pill-btn").addEventListener("click", () => setWindowMode("pill"));
    $("bar-expand-btn").addEventListener("click", () => setWindowMode("full"));
    $("pill-mic-btn").addEventListener("click", () => {
      if (state.stopRequests) return;
      if (pillCanStop()) void emergencyStop();
      else toggleVoice();
    });
    $("pill-to-bar-btn").addEventListener("click", () => setWindowMode("bar"));
    $("pill-expand-btn").addEventListener("click", () => setWindowMode("full"));
    wireFloatingWindowDrag();

    // Custom Composer Pickers
    $("target-btn").addEventListener("click", (e) => {
      e.stopPropagation();
      const open = state.windowRequest?.menu || !$("target-menu").classList.contains("hidden");
      closeAllPickers();
      if (!open) void refreshOpenDesktopWindows("menu");
    });

    $("mode-btn").addEventListener("click", (e) => {
      e.stopPropagation();
      const menu = $("mode-menu");
      const wasHidden = menu.classList.contains("hidden");
      closeAllPickers();
      if (wasHidden) {
        menu.classList.remove("hidden");
        $("mode-btn").setAttribute("aria-expanded", "true");
      }
    });
    $("mode-menu").querySelectorAll(".picker-option").forEach((opt) => {
      opt.addEventListener("click", (e) => {
        e.stopPropagation();
        setMode(opt.dataset.value);
        closeAllPickers();
      });
    });

    document.addEventListener("click", closeAllPickers);

    document.querySelectorAll("[data-settings-mode]").forEach((btn) => {
      btn.addEventListener("click", () => setMode(btn.dataset.settingsMode));
    });
    $("voice-btn").addEventListener("click", toggleVoice);

    $("composer-form").addEventListener("submit", (e) => {
      e.preventDefault();
      if (runBlocked()) return;
      const input = $("composer-input");
      const val = input.value;
      input.value = "";
      runInstruction(val);
    });

    // Exclusive Confirmation Dialog
    $("confirm-approve").addEventListener("click", () => {
      const pending = state.pendingConfirm;
      closeConfirm();
      if (!pending) return;
      if (!sameCommandScope(pending.submittedScope, pending.mode, pending.missionId)) {
        showNotice("The task, mode or target changed. Review the command again before running it.");
        return;
      }
      if (pending.settingsRevision !== state.settingsRevision) {
        if (!$("composer-input").value) $("composer-input").value = pending.prompt;
        showNotice("Model settings changed. Review the command before running it.");
        return;
      }
      commitExecution(pending.prompt, pending.submittedScope);
    });
    $("confirm-cancel").addEventListener("click", () => {
      const pending = state.pendingConfirm;
      closeConfirm();
      if (pending) {
        addActivity(pending.prompt.replace(/\s+in\s+[a-z0-9 ._-]+$/i, ""), `${pending.submittedScope} · Cancelled`);
      }
    });
    $("confirm-backdrop").addEventListener("click", (e) => {
      if (e.target === $("confirm-backdrop")) $("confirm-cancel").click();
    });

    $("notice-dismiss").addEventListener("click", hideNotice);
    const liveStopBtn = $("live-run-stop-btn");
    if (liveStopBtn) {
      liveStopBtn.addEventListener("click", emergencyStop);
    }
    $("clear-history-btn").addEventListener("click", () => {
      clearThread();
    });

    // Settings
    document.addEventListener("pointerdown", pingGuardActivity, { passive: true });
    document.addEventListener("keydown", pingGuardActivity, { passive: true });
    $("theme-light-btn").addEventListener("click", () => setTheme("light"));
    $("theme-dark-btn").addEventListener("click", () => setTheme("dark"));
    $("safety-toggle-btn").addEventListener("click", async () => {
      retireVoice();
      const prev = state.askBeforeSensitive;
      const next = !prev;
      state.askBeforeSensitive = next;
      const btn = $("safety-toggle-btn");
      btn.classList.toggle("on", next);
      btn.setAttribute("aria-checked", String(next));
      const ok = await saveGuardSettings({ ask_before_irreversible: next });
      if (!ok) {
        state.askBeforeSensitive = prev;
        btn.classList.toggle("on", prev);
        btn.setAttribute("aria-checked", String(prev));
      }
    });
    const budgetSaveBtn = $("budget-save-btn");
    if (budgetSaveBtn) {
      budgetSaveBtn.addEventListener("click", () => {
        const raw = Number($("budget-cap-input")?.value);
        if (!Number.isFinite(raw) || raw < 0 || raw > 1000) {
          showNotice("Enter a cap between 0 and 1000 USD.");
          return;
        }
        saveGuardSettings({
          budget_guard_enabled: raw > 0,
          session_budget_cap_usd: raw
        });
      });
    }
    const budgetAckBtn = $("budget-ack-btn");
    if (budgetAckBtn) {
      budgetAckBtn.addEventListener("click", acknowledgeBudgetCheckpoint);
    }
    const budgetResetBtn = $("budget-reset-btn");
    if (budgetResetBtn) {
      budgetResetBtn.addEventListener("click", resetSessionSpend);
    }
    const idleToggleBtn = $("idle-toggle-btn");
    if (idleToggleBtn) {
      idleToggleBtn.addEventListener("click", () => {
        const current = state.auth?.guards?.idle_auto_pause_enabled !== false;
        const next = !current;
        saveGuardSettings({
          idle_auto_pause_enabled: next,
          idle_auto_pause_secs: 25
        });
      });
    }
    $("test-stop-btn").addEventListener("click", emergencyStop);

    // Command Palette
    $("open-palette-btn").addEventListener("click", openPalette);
    $("palette-backdrop").addEventListener("click", (e) => {
      if (e.target === $("palette-backdrop")) closePalette();
    });
    $("palette-input").addEventListener("input", () => {
      state.paletteIndex = 0;
      renderPalette();
    });
    $("palette-input").addEventListener("keydown", (e) => {
      const items = filteredCommands($("palette-input").value);
      if (e.key === "ArrowDown") {
        e.preventDefault();
        state.paletteIndex = (state.paletteIndex + 1) % Math.max(1, items.length);
        renderPalette();
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        state.paletteIndex = (state.paletteIndex - 1 + Math.max(1, items.length)) % Math.max(1, items.length);
        renderPalette();
      } else if (e.key === "Enter" && items[state.paletteIndex]) {
        e.preventDefault();
        const chosen = items[state.paletteIndex];
        state.frecency[chosen.id] = (state.frecency[chosen.id] || 0) + 1;
        closePalette();
        chosen.run();
      } else if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        closePalette();
      }
    });

    // Global keyboard shortcuts
    document.addEventListener("keydown", (e) => {
      const mod = e.metaKey || e.ctrlKey;
      const inInput = ["INPUT", "TEXTAREA", "SELECT"].includes((document.activeElement || {}).tagName);
      const paletteOpen = !$("palette-backdrop").classList.contains("hidden");
      const confirmOpen = !$("confirm-backdrop").classList.contains("hidden");

      if (mod && e.key === "\\") {
        e.preventDefault();
        if (e.shiftKey) {
          setWindowMode(state.windowMode === "pill" ? "full" : "pill");
        } else {
          setWindowMode(state.windowMode === "bar" ? "full" : "bar");
        }
        return;
      }

      if (mod && e.key.toLowerCase() === "k") {
        e.preventDefault();
        if (paletteOpen) closePalette();
        else openPalette();
        return;
      }

      if (e.key === "Escape") {
        if (paletteOpen) {
          e.preventDefault();
          closePalette();
          return;
        }
        if (confirmOpen) {
          e.preventDefault();
          $("confirm-cancel").click();
          return;
        }
        dismissBarNotice();
        if (e.repeat) return;
        const now = performance.now();
        if (state.lastEscAt !== null && now - state.lastEscAt <= 1000) {
          emergencyStop();
          state.lastEscAt = null;
        } else {
          state.lastEscAt = now;
          if (inInput) document.activeElement.blur();
        }
        return;
      }

      if (confirmOpen || paletteOpen) return;

      if (mod && e.key === "1") { e.preventDefault(); setWindowMode("full"); switchView("home"); return; }
      if (mod && e.key === "2") { e.preventDefault(); setWindowMode("full"); switchView("models"); return; }
      if (mod && e.key === "3") { e.preventDefault(); setWindowMode("full"); switchView("settings"); return; }
      if (mod && e.key.toLowerCase() === "d") { e.preventDefault(); if (!e.repeat) toggleVoice(); return; }
      if (mod && e.shiftKey && e.key.toLowerCase() === "l") {
        e.preventDefault();
        setTheme(state.theme === "light" ? "dark" : "light");
        return;
      }

      if (!inInput && state.windowMode === "full" && state.view === "home") {
        if (e.key === "j" && state.history.length > 0) {
          state.keyboardNavActive = true;
          state.selectedRow = Math.min(state.history.length - 1, state.selectedRow + 1);
          renderActivity();
          return;
        }
        if (e.key === "k" && state.history.length > 0) {
          state.keyboardNavActive = true;
          state.selectedRow = Math.max(0, state.selectedRow - 1);
          renderActivity();
          return;
        }
        if (e.key === "c" || e.key === "/") {
          e.preventDefault();
          $("composer-input").focus();
        }
      }
    });
  }

  document.addEventListener("DOMContentLoaded", init);
})();
