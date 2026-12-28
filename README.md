# Slipstream

Slipstream is a macOS app for controlling desktop apps by voice or text. Choose a model to read the screen and plan actions, then use the command bar for a single task or run a longer mission.

The two models have different jobs.

1. A **main driving model** (local, remote, API or ChatGPT through Codex) that sees the screen, plans multi-step workflows, and checks completed work.
2. An optional **fast decision model** (local GGUF on Metal or a Decision API) for quick actions. Simple, unambiguous commands can run locally before either model is called.

## Quick start

### macOS (14+)

```bash
git clone https://github.com/operantboog/open-slipstream.git
cd open-slipstream

# Build the Rust engine and native AppKit Slipstream.app bundle
bash scripts/build-macos-app.sh

# Launch the floating command bar through Launch Services so permissions persist
open -n dist/Slipstream.app --args --mode bar
```

On first run, open Settings inside the app to grant Screen Recording and Accessibility permissions in macOS System Settings.

By default, `scripts/build-macos-app.sh` ad-hoc signs the bundle so anyone can build and run it locally without certificates. If you have an Apple Development certificate and want macOS privacy permissions to survive rebuilds, set `SLIPSTREAM_SIGN_IDENTITY="Apple Development: ..."` before running the script.

### Linux and Windows

These builds support the local web UI, configuration and simulations. The bundled server uses the Mac input backend. Live app activation and desktop input require macOS.

```bash
git clone https://github.com/operantboog/open-slipstream.git
cd open-slipstream

cargo build --release --bin slipstream

# Start the local web UI and mission server on 127.0.0.1
./target/release/slipstream serve --port 18420
```

Open `http://127.0.0.1:18420` in your browser, or check your setup from the terminal:

```bash
./target/release/slipstream doctor
./target/release/slipstream test-model
./target/release/slipstream test-model --decision
```

## Step-by-step setup: Main driving model

Your main driving model handles screenshots, multi-step missions, and final verification. Open **Models (`Cmd+2`)** inside Slipstream to pick one of the four modes below.

**Desktop spending and idle guards (Settings -> Cmd+3).** Slipstream tracks estimated session cloud spend and token usage locally, pauses at 50% of your configurable session spending cap (default `$2.00`), stops at 100%, and pauses interactive cloud sessions after 25 seconds of silence. Provider-side billing limits remain authoritative, and a connection test can use paid tokens. Opening the comparison does not send a test.

### Verified macOS performance (`v0.2.0`)

Across 15 full audited live minutes on macOS (Apple silicon, `report.py` verified, zero wrong clicks, zero physical cursor drift in background mode), Slipstream cleared the published Fastest reference (`322 hits/min` at `178 ms`) on all five routes:

| Route (3 x 60 s each) | Hits / min | Mean latency | Median | p95 | Misses / Drift |
| --- | ---: | ---: | ---: | ---: | ---: |
| Direct native surface | **602.7** | **99.5 ms** | 99.7 ms | 108.2 ms | 0 / 0 |
| Native command bar | **568.3** | **105.4 ms** | 101.3 ms | 132.9 ms | 0 / 0 |
| Direct WebKit canvas | **455.0** | **131.7 ms** | 132.5 ms | 150.1 ms | 0 / 0 |
| WebKit command bar | **442.0** | **135.6 ms** | 133.5 ms | 150.7 ms | 0 / 0 |
| Dense 256-button grid | **440.0** | **136.2 ms** | 133.4 ms | 155.7 ms | 0 / 0 |

All 16 safety refusal controls and all 16 real macOS background typing checks passed, along with 5 of 5 end-to-end daily-driver desktop workflows (channel text export, inbox invoice hunt, gated cloud server update, multi-window strategy research + idle game, and canvas image creation/export) in `9.1 s` to `45.5 s` each. See [docs/performance.md](docs/performance.md) for full trial records, methodology, and historical runs.

**Test connection** times a short text request, including any retries. The main model must return `OK` and have a nonempty model ID. A server may use an alias. This check does not exercise vision, desktop actions or a whole task. Compare connections and test times shows the last verified results in this window. Changing credentials or the endpoint clears the affected result.

Wait for a model change to finish before pressing Run or resuming a task. If another window changes the model or saved credentials, check **Models** and select the destination again. Slipstream keeps a blocked command as a draft and never resends it automatically. A task with different saved settings may need to be restarted. Check for partial work first.

### Option 1: Local model on your machine

The main model uses a loopback address (`127.0.0.1`, `localhost`, or `::1`). The fast decision model has its own setting. **Local + Decision API** means a separate API can receive decision requests. For local processing, use a local decision model or turn quick decisions off, use typed commands and check where your local server runs inference.

During automatic discovery, a saved model must appear in the server's list. If it disappears, start the model or choose another one. An explicit loopback URL can also accept a model alias.

1. Start any local OpenAI-compatible runtime and load a vision-capable model (such as `qwen2.5vl:7b` or `qwen3-vl`):

| Runtime | Default local URL | How to start |
| --- | --- | --- |
| Ollama | `http://127.0.0.1:11434` | `ollama pull qwen2.5vl:7b` |
| LM Studio | `http://127.0.0.1:1234/v1` | Load a model, open Developer, click Start Server |
| llama.cpp | `http://127.0.0.1:8080/v1` | `llama-server -m /path/to/model.gguf --port 8080` |
| vLLM / MLX-VLM | `http://127.0.0.1:8000/v1` | Serve your model on port `8000` |
| Jan | `http://127.0.0.1:1337/v1` | Enable Local API Server in settings |
2. In Slipstream, open **Models (`Cmd+2`)** and select **On this computer**.
3. Click **Scan local servers** to list models from the default runtimes. Saving a loopback URL or choosing a preset limits the scan to that server. Clear the URL and save to restore discovery.
4. Leave the model on **Automatic** to prefer a likely vision model on the first usable server, or select an exact model ID. A listing alone cannot confirm that a model is loaded or supports images.
5. Click **Test connection** to check that the server can complete a short text request.

### Option 2: Private remote GPU server (LAN or Tailscale)

Use this if your vision model runs on another machine on your home network or Tailscale tailnet.

1. Open **Models (`Cmd+2`)** and select **My remote server**.
2. Enter your server's OpenAI-compatible base URL (for example `http://192.168.1.50:8000/v1`).
3. Pick a model from the live `/v1/models` list, or choose `Other model ID...` to type the slug manually.
4. If your server requires authentication, paste the bearer token in **Access token**. Changing the host, port, or path later automatically wipes the old token.
5. Click **Save**, then click **Test connection**.

### Option 3: Paid cloud API key

Slipstream works with OpenAI, Anthropic, Google Gemini, OpenRouter, Groq, Together, Fireworks, DeepSeek, xAI, and any custom OpenAI-compatible endpoint.

1. Open **Models (`Cmd+2`)** and select **Live cloud API**.
2. Pick a provider tab:
   - **OpenAI**, **Anthropic**, or **Gemini** for direct provider APIs.
   - **Custom** for OpenRouter, Groq, Together, Fireworks, DeepSeek, xAI, or your own gateway. Click a quick preset chip or enter your base URL and click **Save URL**.
3. Choose a model from the **Model** dropdown or select `Other model ID...`. The Models view requests a catalog for the selected provider. A preset alone doesn't establish that your account can use it.
4. Paste your API key into the key field and click **Save key**. Keys are written locally with `0600` file permissions to `~/Library/Application Support/Slipstream/secrets/credentials.json` on macOS (`~/.config/slipstream/secrets/credentials.json` on Linux).
5. Click **Test connection** (or run `slipstream test-model` in your terminal).

If you prefer environment variables instead of saving keys in the app, export any of these before launching `slipstream`:

```bash
export OPENAI_API_KEY="sk-..."
export ANTHROPIC_API_KEY="sk-ant-..."
export GEMINI_API_KEY="AIza..."
export AI_GATEWAY_API_KEY="..."   # Used when provider is set to Custom
```

### Option 4 — ChatGPT via Codex

1. Install Codex and sign in to ChatGPT in Codex.
2. Open **Models** in Slipstream and select **ChatGPT via Codex**.
3. Choose **Use Codex**. Slipstream checks the account type and the available settings before it saves your selection.

Each request starts an ephemeral Codex session. Slipstream checks the provider, sandbox, enabled features and tool configuration before submitting the command or screenshot. The current integration requires a profile with no configured MCP servers, even disabled ones. If the checks fail, choose a different model or a compatible profile.

**Disconnect** clears Slipstream’s selection. It leaves Codex signed in and does not select a saved API key for the main model. The old browser sign-in command now points you to Codex.

### Preview commands in Claude Code

**Copy MCP setup** copies the registration command for Claude Code. Review it before running it there. The bundled server previews commands in Dry Run or Guide mode. It cannot send desktop input. Registering it leaves the main model unchanged.

### Automatic compatibility fallbacks

Many local runtimes and third-party gateways reject extra parameters like `reasoning_effort` or `chat_template_kwargs`, and text-only models reject image payloads. Slipstream detects those `400` and `422` responses and automatically retries without the unsupported field (or without images on text-only models). Transient network errors and `429` or `5xx` responses retry with exponential backoff.

If image input fails, the planner can use the listed controls. Before a live click, Slipstream checks the target again. A text-only drag needs a verified control at each end. When a target cannot be verified, select the control by name or choose a model that accepts images.

## Step-by-step setup: Fast decision model (System-1)

With quick decisions enabled, the Mac app can answer **What apps are open?** and **Which app is active?** in whole-screen Drive mode from its local window list. These answers exclude document titles and stay out of the main model’s conversation history. For other quick commands, a decision model can use window and Accessibility metadata to suggest an action. Latency varies with model residency and system load.

You can run the decision model either **locally as a GGUF file** or through a **paid or remote Decision API**, or turn it off anytime.

### Option A: Local GGUF decision model (free, Metal accelerated)

1. Install `llama.cpp` so `llama-server` is on your `PATH`:

```bash
brew install llama.cpp
```

2. Download the quantized `JevK5-4B` decision model into Slipstream's models folder:

```bash
# macOS default models path (on Linux use ~/.config/slipstream/models)
mkdir -p "$HOME/Library/Application Support/Slipstream/models"
curl -L -o "$HOME/Library/Application Support/Slipstream/models/jevk5-4b-v0.3-Q4_K_M.gguf" \
  "https://huggingface.co/alibiserikbay/JevK5-GGUF/resolve/main/jevk5-4b-v0.3-Q4_K_M.gguf"
```

3. Open **Models (`Cmd+2`)**, scroll to **Fast decision model**, switch the toggle on, and make sure **Local GGUF** is selected.
4. If you keep your `.gguf` file somewhere else, paste its full path into **Local GGUF model path** and click **Save** (or export `SLIPSTREAM_DECISION_MODEL_PATH="/path/to/model.gguf"`).
5. Slipstream can launch and manage `llama-server` on `127.0.0.1:18179` (`-ngl 99 -c 2048 -np 1`). If you start it yourself, make sure `/v1/models` reports just the configured file name or its full path. An alias or an ambiguous model list prevents local routing.
6. Click **Test decision model** or run `slipstream test-model --decision --json`. The test requires the correct route (`list_open_apps`), a consistent confidence of at least 58% and no abstention. A failed test exits with a nonzero status. The displayed latency covers the model request. A cold model can take several seconds.

### Option B: Paid or remote Decision API

If you do not want to run local GGUF weights, you can point the fast decision layer at a low-latency paid API or a self-hosted decision server.

1. Open **Models (`Cmd+2`)**, scroll to **Fast decision model**, switch the toggle on, and click **Decision API**.
2. Pick a quick preset or fill in your own server details:

| Preset | Endpoint base URL | Model ID | Protocol |
| --- | --- | --- | --- |
| OpenAI | `https://api.openai.com/v1` | `gpt-6-luna` | `OpenAI Chat` |
| OpenRouter | `https://openrouter.ai/api/v1` | `typesafe/jev-1.14` | `Decisions` |
| Groq | `https://api.groq.com/openai/v1` | `llama-3.1-8b-instant` | `OpenAI Chat` |
| Self-hosted | `http://127.0.0.1:8000/v1` | `openjev-1.1` | `SystemOne` |
3. Select the matching **Protocol** for your server:
   - `OpenAI Chat` calls `/v1/chat/completions` and parses strict JSON choices (works with OpenAI, Groq, Cerebras, OpenRouter, Together, Fireworks, Ollama, and vLLM).
   - `Decisions` calls `/v1/decisions` (OpenAI Decisions and OpenRouter Decisions).
   - `SystemOne` calls `/v1/systemone` (Laya server, JevK5 CUDA runtime, OpenJev, TypeSafe Jev).
4. Click **Save**. Add a key if your service needs one. Remote Decision API services require HTTPS. Local servers can use HTTP with `127.0.0.1`, `[::1]` or `localhost`.
5. Click **Test decision model** (or run `slipstream test-model --decision`) to verify latency and choice parsing.

**How the Decision API chooses a key.** A dedicated saved key takes priority. If it is absent, the process can supply `SLIPSTREAM_DECISION_API_KEY`. That override applies across addresses. Without either, Slipstream can share the main OpenAI key at `https://api.openai.com` on port 443, or the Custom API key at the same normalized base URL, including the case-sensitive path.

To change the address when a dedicated key is saved, use **Replace key** to enter the new address and key together or **Remove** the old key first. Slipstream leaves the saved settings unchanged if it rejects the move. Choose the main model again before running a command. Test the new connection separately.

### Turning the decision model off

Switch **Fast decision model** off in **Models (Cmd+2)** to skip quick decisions. Slipstream cancels local preparation and pending local decisions and stops a server it launched itself. Separately managed servers keep running. This switch hides the test button. Running `slipstream test-model --decision` still requests an explicit probe.

## How it works

Use the full Mac workspace, the floating typing bar (`Cmd+\`) or the voice pill (`Shift+Cmd+\`). The bar expands to show replies and permission requests. Press `Cmd+D` for a single voice command. Stop remains available in the pill while a command runs. When the reply arrives, the pill switches to the bar.

When you change the target in the bar, Run waits for the current app list. You can still edit your draft or press Stop. If the list is unavailable or you edit the draft during the lookup, the target stays as shown. Check it before pressing Run again. Slipstream never resends a draft when a lookup finishes.

**Voice privacy.** Choosing a local model does not configure the system’s speech recognition service. Some browsers send audio to a service for transcription. Use typed commands when audio must stay on the device. See [MDN’s speech recognition guidance](https://developer.mozilla.org/en-US/docs/Web/API/SpeechRecognition).

**Screen sharing.** Slipstream’s own display capture selects windows explicitly and skips recognized Slipstream windows. Other apps can still capture the floating panels. Apple calls [the sharing flag](https://developer.apple.com/documentation/appkit/nswindow/sharingtype-swift.enum/none) a legacy setting. Close or hide the panels before sharing a screen with private information.

```mermaid
flowchart LR
    UI["Desktop UI<br/>Full Window, Bar, Voice Pill"] <-->|Loopback HTTP/WS| Engine["Rust Engine<br/>(slipstream-cli + slipstream-core)"]
    Engine --> S1["Fast Decision Layer (System-1)<br/>Local GGUF llama-server OR Decision API"]
    Engine --> S2["Main Driving Model (System-2)<br/>Local, Remote GPU, or Cloud API"]
    Engine --> OS["Desktop control<br/>macOS Accessibility and CoreGraphics"]
    OS --> AX["Supervised AX Worker<br/>300 ms deadline + SIGKILL recovery"]
```

- With quick decisions enabled, a command such as **Click Preview** can go straight to a unique, enabled control in the chosen Mac app. Slipstream checks the control again before dispatch. Ambiguous or protected targets stop the action.
- Colour commands require quick decisions, a verified target app and control of live input in Background mode. **Click the green button** checks two fresh images of one Mac window against its accessible buttons. Red, orange, yellow, green, blue and purple are supported.
- **Click the blue square** can select a solid colour swatch inside an enabled, named button in the same mode. The window must contain just one patch of the requested colour. Transparency is allowed only in a narrow margin outside every button, such as a rounded window corner. A repeat on an unchanged control requires the square to move clear of its previous location. These local commands require no model call.
- Other quick commands can use the System-1 decision model (local GGUF or Decision API). A decision to abstain is respected.
- Longer tasks run in a persistent SQLite WAL mission loop. Before dispatching a batch, a preflight guard verifies that the active app, process identity, AX worker generation, and display bounds still match what the model planned against.
- Before a model marks a mission finished, a completion assessor checks the recorded evidence log (such as collected timestamps or saved files) against every task requirement.
- On macOS, an isolated worker reads the accessibility tree with a default 300 ms deadline. Interrupted reads retire the worker so a later command cannot consume an older reply. Some field checks still run inside the engine.
- You can place custom `SKILL.md` files (with `## Planning` and `## Verification` sections) inside `<appdata>/skills/` to teach the planner and assessor repeatable workflows.

## Safety controls

**Pasting a table replaces the clipboard.** If a command or task says **Paste unverified**, check the destination before trying again. The Mac engine can confirm that it sent the shortcut. The receiving app may still reject it. [See how the clipboard and destination are checked](docs/performance.md#shortcuts-and-table-pastes).

Stop can interrupt a single command while it waits for the main model or a quick decision. Your prompt stays visible in the conversation. A prompt without a matching reply stays out of the next model request. Stop cannot recall data already sent to a provider.

**Changing models keeps the transcript visible.** Slipstream only reuses earlier conversation turns for a matching app or screen scope and the same saved model settings. Saving a different key or decision model can also start a fresh context. Clients connected to one engine share its conversation. Start a new thread if you switch accounts or change the service behind a saved address.

- In Background mode on macOS, typing checks the editable field and verifies each inserted span. If the field changes or the edit cannot be confirmed, check for partial text before trying again. The [typing checks](docs/performance.md#verifying-background-edits-on-macos) cover dropped input, browser fields and changes of focus.
- Press `Escape` twice within one second to stop the worker. You can also use Stop in the app. Slipstream requests release of held keys, modifiers and mouse buttons. If it reports a problem or no confirmation appears, check for held inputs before continuing.
- Password fields (`AXSecureTextField` and macOS Secure Input), CAPTCHAs, 2FA prompts, destructive shell commands, and unconfirmed message sends pause the run and ask a human to step in.
- On-screen text, clipboard contents, and Accessibility labels are passed as untrusted data. Emails, 6-digit codes, and common API token prefixes are scrubbed from Accessibility labels before remote calls.
- Saved API keys and bearer tokens are written atomically with `0600` file permissions.

See [SECURITY.md](SECURITY.md) for the full threat model.

## Commands

```bash
slipstream serve [--port 18420]           # Run the local UI and mission API server
slipstream desktop [--mode full|bar|pill] # Launch the native desktop window
slipstream doctor                         # Check OS permissions, local runtimes, and saved keys
slipstream test-model                     # Probe the active main model and print latency
slipstream test-model --decision          # Probe the active fast decision model (local or API)
slipstream bench --suite all              # Run simulated control and mission checks
slipstream mcp                            # Preview MCP commands over stdio in Dry Run or Guide
```

## Measuring response time

The latest [measured Mac build](docs/performance.md#latest-measured-build) exceeded the published Fastest figures on three direct native moving-square runs. The command bar and WebKit groups fell short. One run stopped after a change in the sampled cursor position. The cause is unresolved. Newer changes have only been tested offline.

The [Mac response benchmark](docs/performance.md) records real AppKit and WebKit callbacks. You can submit a command directly or through the bundled form in a visible, isolated panel. Results are reported separately by input method and interface. The built-in `bench` command checks simulated control flows and exits with a nonzero status if a check fails.

## Project layout

| Crate | Responsibility |
| --- | --- |
| `slipstream-core` | Orchestrator, safety gate, loopback/private network locks, completion assessor, step ledger, context compaction, skill loader |
| `slipstream-compat` | Newline-terminated action DSL parser and KV-cache-stable prompt prefix builder |
| `slipstream-ground` | Visual grounding cascade, contrast/OCR matcher, non-recursive zoom guard |
| `slipstream-decide` | System-1 decision router (`llama-server` GGUF logprobs + HTTP `/v1/decisions`, `/v1/systemone`, `/v1/chat/completions`) |
| `slipstream-providers` | Local runtime discovery, cross-platform appdata paths, model packs |
| `slipstream-audio` | Early-start voice clause dispatch and spoken barge-in |
| `slipstream-macos` | Direct `AXUIElement` FFI, CoreGraphics window enumeration, supervised AX worker, HID input |
| `slipstream-windows` | Windows platform scaffolding, separate from the bundled server |
| `slipstream-linux` | Linux display detection and platform scaffolding |
| `slipstream-mcp` | Model Context Protocol stdio bridge |
| `slipstream-cli` | Main binary: HTTP/WS server, mission engine, credential store, benchmarks |

## License

[MIT](LICENSE)
