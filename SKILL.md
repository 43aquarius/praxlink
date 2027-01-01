---
name: praxlink
description: Install, configure, verify, and troubleshoot PraxLink (cross-device Rust MCP Runtime & Android Node) across Windows, macOS, Linux, and Android.
license: Apache-2.0
metadata:
  repository: https://github.com/43aquarius/praxlink
  releases: https://github.com/43aquarius/praxlink/releases/latest
---

# PraxLink AI Setup & Operations Playbook (`SKILL.md`)

Use this playbook when the user asks you to install, upgrade, connect, configure, or troubleshoot **PraxLink** on their machine, remote servers, or Android device.

## Safety & Execution Rules

1. **Never echo raw secrets**: Mask `--token`, `--mcp-token`, `--node-token`, and proxy credentials in logs, screenshots, and issue reports. Prefer role-scoped tokens (`--auto-split-tokens` or dedicated `PRAXLINK_MCP_TOKEN` / `PRAXLINK_NODE_TOKEN`).
2. **Verify release integrity**: Always verify downloaded binaries against `SHA256SUMS.txt` (and optionally `gh attestation verify`) before executing.
3. **Confirm destructive or system-wide actions**: Ask the user before opening firewall ports, modifying `systemd` / Windows Scheduled Tasks, or terminating existing processes.
4. **Stay lightweight**: Keep core binaries small; install optional tunnel addons (`tsbridge`, `cloudflared`, `ngrok`) only when public HTTPS or Tailscale traversal is actually needed.

---

## Step 1: Detect the Target Environment

Run a quick non-destructive probe first:

- **OS & Architecture**: `uname -srm` (Linux/macOS) or `[System.Environment]::OSVersion; $env:PROCESSOR_ARCHITECTURE` (Windows PowerShell).
- **Existing installation**: Check `which praxlink` / `Get-Command praxlink`, running `praxlink` processes, and whether `praxlink.db` or legacy `forgedock.db` exists.
- **Network & Proxy**: Check if `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, or `NO_PROXY` are set, and whether GitHub Releases and the target Hub are directly reachable.

---

## Step 2: Download & Verify Official Release Artifacts

Fetch the latest version tag from GitHub Releases (`https://github.com/43aquarius/praxlink/releases/latest`):

| Platform | Release Asset | Target Binary |
| :--- | :--- | :--- |
| Windows (`x86_64`) | `praxlink.exe` | `praxlink.exe` |
| Linux (`x86_64`) | `praxlink-linux.tar.gz` | `praxlink` |
| macOS (`arm64`) | `praxlink-macos.tar.gz` | `praxlink` |
| Android (`8.0+ / API 26+`) | `praxlink.apk` | Sideload APK (`adb install -r praxlink.apk`) |

### Checksum & Build Provenance Verification

**Linux / macOS:**
```bash
TAG="$(curl -fsSL https://api.github.com/repos/43aquarius/praxlink/releases/latest | grep -m1 '"tag_name"' | cut -d'"' -f4)"
BASE="https://github.com/43aquarius/praxlink/releases/download/${TAG}"
ASSET="praxlink-linux.tar.gz" # or praxlink-macos.tar.gz

curl -fL -o "$ASSET" "${BASE}/${ASSET}"
curl -fL -o SHA256SUMS.txt "${BASE}/SHA256SUMS.txt"
grep " ${ASSET}\$" SHA256SUMS.txt | sha256sum -c -
# Optional (if GitHub CLI `gh` is installed):
gh attestation verify "$ASSET" --repo 43aquarius/praxlink

tar -xzf "$ASSET" && chmod +x praxlink
```

**Windows (PowerShell):**
```powershell
$tag = (Invoke-RestMethod "https://api.github.com/repos/43aquarius/praxlink/releases/latest").tag_name
$base = "https://github.com/43aquarius/praxlink/releases/download/$tag"
Invoke-WebRequest "$base/praxlink.exe" -OutFile "praxlink.exe"
Invoke-WebRequest "$base/SHA256SUMS.txt" -OutFile "SHA256SUMS.txt"
$expected = (Select-String -Path SHA256SUMS.txt -Pattern ' praxlink\.exe$').Line.Split(' ')[0]
$actual = (Get-FileHash .\praxlink.exe -Algorithm SHA256).Hash.ToLower()
if ($actual -ne $expected) { throw "SHA-256 mismatch! expected=$expected actual=$actual" }
```

---

## Step 3: Deploy According to User Topology

### Topology A — Single Machine Local Mode (Fastest Start)
Runs both the Hub control plane (`/mcp`, `/ui`, `/health`) and an embedded local execution node:
```bash
./praxlink local \
  --workspace /path/to/workspace \
  --listen 127.0.0.1:8765 \
  --token "<ADMIN_TOKEN>" \
  --auto-split-tokens
```

### Topology B — Central Hub + Remote Nodes (Multi-Device Mesh)
1. **Hub (VPS or LAN server)**:
   ```bash
   ./praxlink hub \
     --listen 0.0.0.0:8765 \
     --token "<ADMIN_TOKEN>" \
     --mcp-token "<MCP_TOKEN>" \
     --node-token "<NODE_TOKEN>"
   ```
2. **Remote Node (Windows / macOS / Linux behind NAT)**:
   ```bash
   ./praxlink node \
     --hub "wss://<HUB_HOST>/ws/node" \
     --hub-fallback "ws://<BACKUP_HOST>:8765/ws/node" \
     --id "<NODE_ID>" \
     --token "<NODE_TOKEN>" \
     --workspace "/path/to/workspace"
   ```
   - Supports `--proxy http://127.0.0.1:7897` (or `socks5://` / `socks5h://`, or `PRAXLINK_PROXY` / `HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY`, respecting `NO_PROXY`).
   - Pass `--no-proxy` to ignore environment proxy variables and connect directly.
   - Pass repeatable `--hub-fallback` (or comma-separated `PRAXLINK_HUB_FALLBACK`) for automatic 1-second failover if the primary endpoint resets.

### Topology C — Android Dual-Engine Node (QR Pairing or Manual)
1. Install `praxlink.apk` (`adb install -r praxlink.apk` or sideload on device).
2. *(Recommended)* Start **Shizuku** via Android Wireless Debugging and tap **Authorize Shizuku** in PraxLink for stealth UID 2000 `InputManagerGlobal` input, privileged `UiAutomation` UI trees (no System Accessibility needed), zero-inertia `mode="held_drag"` scrolling, `seq`/`stale_ref` guards, and background `VirtualDisplay` (`screen=1`).
3. **Fastest — QR Code Pairing**: Open Hub Web Console (`/ui`) → **Pair Android Node** to generate a single-use SVG QR code / `praxlink://pair?...` deep link (via `/api/pairing/create`), then scan it in PraxLink Android (built-in Camera2 scanner) to auto-fill Hub URL, Node ID, and `--node-token` (optionally marking the node trusted).
4. **Manual fallback**: Enter Hub WebSocket URL (`wss://<HUB_HOST>/ws/node`), Node ID, and `--node-token`, select **Auto** mode, and tap **Connect to Hub**.
5. *(Optional)* **Notifications & On-Demand MJPEG Preview**:
   - Grant **Notification Access** in PraxLink to enable `desktop_notifications` (`list`, `dismiss`, `dismiss_all`; bounded 100-entry ring buffer, `privacy_mode=true` masks OTP/banking bodies; zero background overhead when left OFF).
   - In Standalone Local MCP mode, open `GET http://<device-ip>:8765/stream?token=<LOCAL_TOKEN>&fps=2&max_edge=640&quality=60` for an authenticated, on-demand low-power MJPEG live preview (max 2 clients, 10-minute cap, auto-stops at `THERMAL_STATUS_SEVERE`).

### Windows Virtual Display (VDD) Isolation (Zero Bundled Drivers)
PraxLink supports background/secondary display workflows on Windows without bundling any kernel driver binaries:
- **Probe displays & VDD driver (L0)**: Call `desktop_window(action="list_displays")` (returns enriched `is_virtual`, `virtual_candidate`, `recommended_virtual_screen`, and `vdd` summary) or `desktop_window(action="vdd_status")`.
- **On-demand driver**: If no virtual display driver is installed, install [Virtual-Display-Driver (MTT VDD)](https://github.com/VirtualDrivers/Virtual-Display-Driver) on demand.
- **Toggle Windows VDD adapter (L2 approval)**: Call `desktop_window(action="vdd_enable")` or `vdd_disable` (uses built-in `pnputil`; strictly whitelists recognized virtual adapters and refuses to touch physical GPUs). If running non-elevated, follow the returned `elevation_command`.
- **Move windows & capture virtual screen**: Call `desktop_window(action="move_to_display", app="...", virtual_display=true)` (L1; handles negative coordinates and clamps oversized windows), then pass `virtual_display: true` to `desktop_screenshot` or `desktop_batch`.

### Compact Tool Profile & MV3 Browser Extension Bridge
- **Compact MCP Tool Profile** (reduces initial `tools/list` prompt overhead while keeping full L0/L1/L2 & audit enforcement):
  - Start Hub with `--tool-profile compact` (or `PRAXLINK_TOOL_PROFILE=compact`), or override per client via `?tool_profile=compact` / `X-PraxLink-Tool-Profile: compact` (also supported by `praxlink install-mcp --tool-profile compact`).
  - Exposes 17 high-frequency core tools plus `discover_tools` and `invoke_tool` (non-recursive; inherits inner tool's risk tier, HITL approval, E-STOP, and SQLite audit name).
- **MV3 Browser Extension Bridge (`apps/browser-extension`)** (drive existing Chrome/Edge logins without `--remote-debugging-port` or browser restart):
  - `praxlink local`, `hub`, and `node` automatically start a loopback-only WebSocket bridge on `127.0.0.1:9334` (`--browser-bridge-port`, set `0` to disable) and persist a 256-bit Bearer token in `<workspace>/.praxlink/browser-bridge-token.txt`.
  - Load `apps/browser-extension` unpacked in Chrome/Edge, paste the token and set a **Profile Alias** (e.g. `Work`), then call any `browser_*` tool with `backend="auto"` (default) or `backend="extension"` + `profile_alias`.

### Optional External Tunnel Addons (Zero Bloat Default)
Only install if the user needs public HTTPS for ChatGPT/Gemini Web or Tailscale connectivity:
```bash
praxlink addon list
praxlink addon install cloudflared   # or tsbridge | ngrok
praxlink local --workspace . --token "<ADMIN_TOKEN>" --tunnel cloudflared
```

---

## Step 4: Self-Check & Wire Up AI Clients

1. **Run built-in diagnostics**:
   ```bash
   praxlink doctor --workspace /path/to/workspace --hub http://127.0.0.1:8765 --redact
   ```
2. **Verify `/health`**:
   ```bash
   curl -fsS http://127.0.0.1:8765/health
   ```
3. **Auto-configure local MCP clients (safe merge + `.bak` backup)**:
   ```bash
   praxlink install-mcp --target cursor --url http://127.0.0.1:8765/mcp --token "<MCP_TOKEN>" --dry-run
   praxlink install-mcp --target cursor --url http://127.0.0.1:8765/mcp --token "<MCP_TOKEN>"
   ```
   Supported targets: `claude-desktop`, `claude-code`, `cursor`, `windsurf`, `vscode`, `cline`, `all` (or `--path <FILE>`).
4. **Cloud Web AI (ChatGPT Web / Gemini Web)**:
   - Expose Hub over HTTPS (reverse proxy / `cloudflared` / Tailscale Funnel).
   - Add Custom MCP Server URL `https://<your-domain>/mcp` with Bearer Token `<MCP_TOKEN>`.
   - Open `http://127.0.0.1:8765/ui` (or `https://<your-domain>/ui`) to verify nodes and approvals.

---

## Step 5: Troubleshooting Playbook

| Symptom | Root Cause | Fix |
| :--- | :--- | :--- |
| `10054` / `Connection reset by peer` when connecting Node to `wss://` behind Cloudflare/CDN | Direct TLS/SNI reset or unstable ISP route | Add `--proxy http://127.0.0.1:<port>` (or `socks5h://...`) AND/OR add a direct/Tailscale backup URL via `--hub-fallback`. |
| Windows upgrade fails with `Access Denied` / file in use | Running `praxlink.exe` (or Scheduled Task auto-restart) locks the binary | Stop the Scheduled Task/service and existing `praxlink.exe` process first, replace `praxlink.exe`, verify version (`praxlink.exe --version`), then restart a single instance. |
| Linux `systemd` service cannot see `/tmp` artifacts or local sockets | `PrivateTmp=true` or wrong `WorkingDirectory` in unit file | Check `systemctl cat praxlink`, ensure `WorkingDirectory` points to the workspace and adjust `PrivateTmp` if sharing temp files with host tools. |
| macOS `desktop_*` tools return empty trees | Terminal / launcher lacks macOS Accessibility permission | Grant Accessibility permission under *System Settings -> Privacy & Security -> Accessibility*, then restart `praxlink`. |
| Android node disconnects in background (HyperOS / MIUI) | Aggressive battery optimization / killed Accessibility | Disable battery restrictions for both PraxLink and Shizuku, enable Auto-start, lock in Recents, and use **On-demand Accessibility** (auto-heals and turns off after 60s idle). |
| `browser_navigate_snapshot` fails while Chrome/Edge is open | Default browser profile lock | Pass `auto_launch: true`; PraxLink spawns an isolated debugging profile per port. |
| Windows `desktop_window(action="vdd_enable")` returns `requires_elevation: true` | `pnputil /enable-device` requires Administrator privilege | Run the returned `Start-Process pnputil -Verb RunAs ...` command once or run the Windows node elevated. |

---

## Step 6: Privacy-Safe Bug Report Bundle

When filing an issue or asking for help, ALWAYS collect redacted diagnostics so no home paths, private domains/IPs, or tokens leak:

```bash
praxlink doctor --redact --json
```

Include:
1. Output of `praxlink doctor --redact --json`
2. Exact command invoked (with tokens replaced by `<REDACTED>`)
3. Last 30 lines of logs (confirming no raw credentials or private domains appear)
