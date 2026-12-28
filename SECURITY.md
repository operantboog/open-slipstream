# Security policy

Slipstream clicks, types, and reads the screen on your computer, so safety checks live in the runtime itself.

## Built-in protections

- Prompt injection boundary: on-screen text, clipboard contents, window titles, and Accessibility labels are treated strictly as data. Destructive file actions, outbound message sends, and payment steps require confirmation.
- Human gates: password inputs (`AXSecureTextField` and macOS Secure Input), CAPTCHAs, Cloudflare Turnstile, reCAPTCHA, hCaptcha, and 2FA screens pause the mission (`PausedHumanGate`). Slipstream never attempts to solve or bypass anti-bot checks.
- Network boundaries: local mode enforces a loopback lock (`127.0.0.1`, `::1`, `localhost`) before opening a socket. Remote mode blocks cleartext public WAN URLs and wipes any saved bearer token whenever the server host, port, or path changes.
- Credential storage: API keys and bearer tokens are written atomically with `0600` owner-only permissions outside the repository and are masked in UI status responses.
- Emergency stop: pressing `Escape` twice within one second from any app, or taking over the mouse or keyboard during an autonomous run, halts execution and releases every held key and mouse button immediately.

## Reporting a vulnerability

Do not open a public GitHub issue for security bugs. Use GitHub Security Advisories on this repository and include the affected crate or file, steps to reproduce, and any suggested fix.
