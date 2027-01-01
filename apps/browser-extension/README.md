# PraxLink Browser Bridge (MV3 Chrome / Edge Extension)

Zero-dependency Manifest V3 extension that reverse-connects your existing Chrome or Edge browser profile to a local PraxLink `local`, `hub`, or `node` process over a loopback-only (`127.0.0.1`) WebSocket.

## Why use the extension backend?

- **No browser restart required**: Keep your daily browser open with existing logins, cookies, and extensions.
- **No `--remote-debugging-port` flag**: Commands run in-process through `chrome.debugger` (`navigator.webdriver` stays `false`).
- **Multi-profile routing**: Load the extension in multiple Chrome/Edge profiles (e.g. `Work`, `Personal`) and target any of them with `profile_alias: "Work"`.
- **Works across PraxLink Mesh**: Install the extension on a remote Windows/macOS `praxlink node` machine and let your central Hub drive its browser transparently.
- **Auto-detach on idle**: Automatically detaches `chrome.debugger` after 60 seconds of inactivity (configurable in the popup) so Chrome's debugging banner does not linger.

## Setup (30 seconds)

1. Start PraxLink (`praxlink local`, `praxlink hub`, or `praxlink node`). By default it starts the loopback extension bridge on `127.0.0.1:9334` (configurable via `--browser-bridge-port`, or set to `0` to disable) and writes a 256-bit token to:
   ```text
   <workspace>/.praxlink/browser-bridge-token.txt
   ```
2. Open `chrome://extensions` (or `edge://extensions`), enable **Developer mode**, and click **Load unpacked** -> select `apps/browser-extension`.
3. Click the **PraxLink Bridge** toolbar icon:
   - Set **Profile Alias** (e.g. `default`, `Work`, `Personal`).
   - Paste the token from `.praxlink/browser-bridge-token.txt`.
   - Click **Save & Connect**. The badge turns green (`ON`).

## Using from MCP tools

All 11 `browser_*` tools work transparently with zero workflow changes:

- **Automatic routing (`backend: "auto"`, default)**: When at least one extension profile is connected and no explicit CDP flags (`debug_port`, `profile_mode`, `profile_dir`, `auto_launch`) are passed, tools route through the extension automatically; otherwise they fall back to standard CDP.
- **Explicit extension routing**: Pass `backend: "extension"` and optionally `profile_alias: "Work"`.
- **Check connected profiles**: Call `browser_profiles(action="list")` to inspect `extension_bridge.connected_profiles` alongside local CDP profiles.

## Security model

- The Rust bridge binds strictly to `127.0.0.1` and rejects non-loopback `Host` headers.
- Every WebSocket handshake requires the 256-bit Bearer token verified in constant time.
- The extension requests only minimal MV3 permissions (`debugger`, `tabs`, `storage`, `alarms`) with zero remote scripts or telemetry.
