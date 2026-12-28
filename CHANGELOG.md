# Changelog

All notable changes to Slipstream are documented in this file.

## [0.3.0] - 2026-12-27

### Added
- **FlashCUA Compact RIL & Streaming Action Extractor (`slipstream-compat::ril`):** Natively parses FlashCUA's ultra-compact bracketed interaction syntax (`«click!x,y»`, `«double!x,y»`, `«right!x,y»`, `«drag!x1,y1,x2,y2»`, `«scroll!dy»`, `«type!"..."»`, `«key!cmd,l»`, `«noop!»`, `«done!"..."»`, `«fail!"..."»`) alongside Slipstream's native newline DSL, with quote-aware key splitting, coordinate scaling, and UTF-8-safe incremental token extraction.
- **Universal SSE Token Streaming & Older-Frame Thumbnail Compaction (`flashcua.rs`):** Upgrades OpenAI-compatible rig and cloud endpoints with live SSE streaming (`stream: true` + `stream_options.include_usage` with seamless JSON fallback), rolling compact JPEG thumbnails (`512 px` wide, `detail: "low"`) for prior mission screenshots (auto-cleared across app switches, ROI zooms, and window replans), and exact `Elapsed Since Last Action` pacing cues so models wait cleanly for UI animations instead of double-clicking.
- **Optional Real-Time GPU Backend Toggle (Setup 2):** Adds a one-click **GPU** switch in the floating typing bar and Home composer plus a full **Real-Time GPU backend** configuration card in Models supporting both persistent keep-alive **Streaming OpenAI** endpoints and FlashCUA's **`ninfer` `/v1/chat/serialized`** protocol (with `cache_boundary` markers and GBNF RIL grammar), `0600` masked bearer token storage, live latency/TTFT connection testing, LAN/Tailscale private endpoint validation, automatic fallback to the primary model, and full preservation of macOS accessibility, Local Air-Gap sovereignty, spending/idle brakes, and safety gates.

## [0.2.1] - 2026-12-27

### Added
- **Installed macOS Application Catalog (`app_catalog`):** Scans `/Applications`, `~/Applications`, and `/System/Applications` (including iOS-on-Mac `WrappedBundle/Info.plist` apps) with a 60-second cache so the planner resolves installed app names and bundle aliases accurately in Drive + Whole Screen scope without guessing.
- **Vision-Grounded Completion Assessor:** Passes the live final screenshot (`frame_jpeg`) to the Completion Assessor while preserving deterministic verification checks as a non-overridable floor, enabling accurate verification on canvas, web, Electron, and iOS-on-Mac apps with sparse accessibility trees.
- **Point-Level Accessibility Safety Gate (`AXUIElementCopyElementAtPosition`):** Verifies live vision-coordinate clicks directly at the target pixel (`40 ms` timeout) so complex apps whose full accessibility walk truncates remain clickable while failing closed on secure/password fields, CAPTCHA/2FA gates, cross-process targets, and destructive controls.
- **Accessibility-First Mission & Snag Recovery:** Structural multi-step intent routing, scope-pinned clarification stitching, `failed_approaches` replan memory, expanded live snag recovery retries, and plain-English blind/disabled-accessible readouts.

### Fixed
- **Deep Accessibility Tree Blackouts:** Raised supervised window-scan bounds (`4096` nodes, depth `64`, `1100 ms` budget / `1400 ms` worker deadline) while keeping `180 ms` visual-button fast paths unchanged; tolerated virtualized scroll-container geometry (`> 1M px`), UIKitForMac `CFNumber` booleans, and clipped non-input scroll-edge labels mentioning `"password"`.
- **Notification Center Fullscreen Click Occlusion:** Bounded macOS layer-23 `Notification Center` banner host geometry to the top-right toast strip so active corner notifications no longer block clicks across the rest of the desktop.
- **Cold Application Launch Reliability:** Extended cold-launch activation and focus-confirmation windows (`12 s` with `25 ms` Stop/Escape polling) and tightened local System-1 HTTP timeout (`2.5 s`) so cold launches and clarifying replies never stall.

## [0.2.0] - 2026-12-27

### Added
- **Desktop Guardrails & Live Calibration:** Added idle-hold auto-release, focus-loss pause/confirm guards, per-session rate/spend caps, and calibrated desktop trial + daily-driver workflow harnesses (`15/15` desktop trials, `6/6` daily-driver workflows).
- **MIT License Standardization:** Standardized all crates, scripts, and documentation under the MIT license.

## [0.1.0] - 2026-12-24

### Added
- **Universal Model Support:** Plug in any local server (Ollama, LM Studio, llama.cpp, vLLM, MLX-VLM, Jan, or custom loopback URL), private GPU server over LAN/Tailscale, or cloud API (OpenAI, Anthropic, Gemini, OpenRouter, Groq, Together, Fireworks, DeepSeek, xAI, or any OpenAI-compatible endpoint).
- **Live Connection Tester:** Built-in `POST /api/credentials/test` endpoint, UI **Test connection** button across every mode, and `slipstream test-model` CLI command.
- **Autonomous Mission Reliability Engine:** Observation-bound preflight freshness guard, Evidence-Gated Completion Assessor with citation verification, compact step ledger with lossless context compaction, `SKILL.md` loader, mission resume config-fingerprint lock, non-recursive zoom guard, and supervised macOS Accessibility child worker (`300 ms` deadline + `SIGKILL` recovery).
- **Native macOS Desktop Shell:** Full workspace (`760 × 640`), draggable Floating Typing Bar (`600 × 56`, `⌘\`) with expandable answer drawer, and Floating Voice Pill (`276 × 48`, `⇧⌘\`), capture-excluded and Fullscreen-Space safe.
- **Hardware-Hold & Safety Invariants:** Sub-millisecond physical key/mouse release, `Esc×2` global kill switch, CAPTCHA/2FA/Secure-Input fail-closed `PausedHumanGate`, and automatic compatibility fallbacks + exponential HTTP retries across all model providers.
- **MIT Open-Source Release:** Portable cross-platform paths, ad-hoc default macOS build script, GitHub Actions CI workflow, `CONTRIBUTING.md`, and `SECURITY.md`.
