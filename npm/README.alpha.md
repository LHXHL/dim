# Dim

Dim is a Rust coding agent with a terminal scrollback interface.

Install the Rust alpha with Node.js `^22.19.0 || >=23.11.0` and optional dependencies enabled:

```sh
npm install -g dimcode-alpha@alpha
dima
```

The alpha installs only `dima` and uses `~/.dimcode-alpha`. It can coexist with the earlier CLI; sessions and account files are not automatically migrated.

Once a Rust beta (`0.6.0-beta.0` or later) is published to `dimcode@beta`, install it with the commands below. Until then, `dimcode@beta` still installs the earlier v2 TypeScript CLI. `dimcode@latest` stays on v2 until the Rust CLI reaches stable.

```sh
npm install -g dimcode@beta
dim
```

`dimcode-alpha` and `dimcode` keep independent homes (`~/.dimcode-alpha` and `~/.dimcode`) and upgrade within their own channels.

The platform package contains the native CLI and App Server; installation does not download executables or run install scripts.

Use `dima --help` for configuration and session commands. Platform packages are built for macOS arm64/x64, Linux arm64/x64 and Windows arm64/x64. Availability depends on verified release artifacts.

TypeScript plugins can import named-service types with
`import type { PluginFiles, Settings, Sessions, ProviderService, ToolRegistry, SessionMethods, GuideEntries } from 'dimcode-alpha/plugin'`.
See the [plugin authoring skill](https://github.com/arcships/dim/blob/main/runtime/plugins/plugin-authoring/skills/plugin-authoring/SKILL.md).
The type-only entry adds no runtime code or plugin registration.

The root `LICENSE` contains the MIT license text for both Dim's original source and Aimux (copyright 2026 arcships). See `NOTICE` for distribution attribution. Native platform packages include `licenses/RUST-THIRD-PARTY-NOTICES.txt` and terminal library licenses under `licenses/grok-build/`. The optional `dimcode-web` package includes `web/THIRD-PARTY-NOTICES.txt`, covering its JavaScript dependencies and Geist fonts under their own licenses. Bundled plugins retain the license files supplied by their npm packages.

### Share an App Server

For Dim account access, enable **Dim account remote access** under **Settings → Remote access** on the hosting computer. Choose **Add device** to show its invitation. On the other computer, sign in and run `dima share account claim` to enter the code. Open `/devices`, select the authorized computer, then open a Session or choose a directory to start one. Select **This computer** to return. The host can remove a device under **Authorized devices**.

For a shell command, use `dima share account computers` to list authorized computers. Copy the selector beside the computer name and use it in `dima share account connect SELECTOR -- mcp list`. The selector stays with the same computer when names change.

On the computer you want to control, open `/settings → Remote access` and turn on **Allow connections to this computer**, or run `dima share enable` in a shell. Select **New pairing code** or run `dima share pair-code` to get a code for one computer. It expires in five minutes. Generating another code replaces the unused one. Sharing starts off and stays available when you exit the TUI while the App Server is running.

On the computer at the keyboard, start `dima` and open `/devices` from Home or a conversation. Select a computer or choose **Add by address**. On first use, enter the pairing code displayed on the other computer. Leave **Remember on this computer** selected to reconnect using the saved credential. When upgrading from long sharing tokens, rediscover each computer or enter its address and pair again with a fresh code.

```text
/devices
  +-- This computer
  +-- Office PC
        +-- Active session   /srv/project  -> open conversation
        +-- New session...                 -> browse from root
                                              or enter an absolute path
                                              -> Start a session here
```

The lower composer border shows the selected computer beside the project path, for example `Office PC:/srv/project`. A new workspace stays empty until the first message or shell command. Open `/devices` again to switch computers. An interrupted connection offers to reopen the same session with its unsent draft.

For a remembered computer, `dima --target "Office PC"` opens its active sessions directly. Add `--resume SESSION_ID` or `--cwd /srv/project` to open a specific conversation or directory. Use the same target option for scripts, for example `dima --target "Office PC" --cwd /srv/project exec -p "Run the tests"`.

On the computer at the keyboard, run `dima share discover` to see nearby LAN candidates and online tailnet nodes tagged `tag:dim-share`. In an interactive terminal, discovery and status show names and available IPs. Use `share discover --json` or `share status --json` for full route data. Redirecting the output also produces JSON. You can also add a LAN address or Tailscale MagicDNS name directly in Computers.

For LAN sharing, allow TCP ports 7443 and 7444 on the sharing computer by default. Select the discovered computer or enter its IP in Computers. Dim uses the advertised port for discovered entries and the default port for a new IP. Dim verifies the computer, enrolls a client certificate on first contact and locates the terminal port. Revoking all pairings disconnects clients and requires them to pair again.

**Open the remote TUI from a shell.** Run the following in your terminal. At the first prompt, type the pairing code from the computer you want to control and press Enter. Input is hidden. Successful pairing opens an interactive TUI on that computer.

```text
$ dima share connect <address>
Pairing code: _
    |
    +-- Enter --> remote TUI
```

For Tailscale sharing, sign both computers in to the same tailnet. On the sharing computer run `dima share tailscale allow <client-MagicDNS-name>` (or use an allowed `tag:NAME`) and `dima share enable`. Permit TCP port 7445 in your tailnet policy. For automatic discovery, assign `tag:dim-share` to the sharing computer in Tailscale. Manual entry accepts a MagicDNS name or a tailnet IPv4 address without this discovery tag. Use the MagicDNS name for IPv6 nodes so the link can try the addresses advertised for that computer. Connect with `dima share connect tailscale://<sharing-computer>` or choose Tailscale in Computers. Once both routes have independently verified the same Dim public key, reconnecting by name can use either route with the saved credential.

To use an embedded Tailscale node, select a hostname with `dima share tailscale backend <hostname>` and supply a Tailscale auth key in `TS_AUTHKEY` to the process starting the node. Its state persists under the selected Dim home. On the client, the first embedded dialing node is named `<hostname>-dial-1`. Concurrent connections use additional numbered nodes, which can share an allowed tailnet tag. Select `system` to use the system daemon again. Remote access reads the running listener’s status. An expired node key removes the Tailscale address until the node is authorized again. A second connection from the same allowed node can be cancelled while the first terminal stays connected.

**Run one remote CLI command.** Put the command after `--`. For example, `dima share connect <address> -- mcp list` prints the target's MCP configuration and returns to the shell. A previous successful pairing lets you run this without entering a new code. Connecting by computer name tries its last successfully remembered address first. Entering a saved address tries that address first, then the other verified addresses for the same computer. For a specific target directory, use `dima share connect <address> -- --cwd /srv/project mcp list`. To reopen a known session in the TUI, use `dima share connect <address> -- --resume <session-id>`.

In **Computers**, selecting a computer with several remembered addresses opens its address list. The last successful address is selected. Use the arrow keys and Enter to choose another.

```text
Computers               Office · Addresses
> Office    Remembered  > LAN         192.168.1.42
                          Tailscale
```

Use `--no-remember` for a one-time pairing. After **Revoke all pairings** or `dima share reset`, generate a fresh code for each client and enter it with `dima share connect <address> --pair`. Revoking all pairings or turning sharing off disconnects existing remote terminals. Remote access in Settings always controls the computer at the keyboard.

If you replace or reinstall a computer at a saved address, select its remembered row in **Computers**, press **Ctrl+X**, then **y** to forget its local pairing. From the CLI, run `dima share forget <saved-address-or-name>`. Computers numbers duplicate names (for example, Office-1 and Office-2). Select a row there, or use a unique saved IP. If a name or IP matches several computers, the CLI lists the candidates and keeps every pairing. Each remembered row identifies a verified instance public key across connection methods. Add the address again and enter the replacement computer’s new pairing code.

```text
Computers                         Computers
> Office    Remembered    Ctrl+X   Forget the saved pairing for Office?
                                  y confirm · Enter/Esc cancel
```

Run offline database maintenance (including `daemon vacuum` and raw Timeline `export`), migration, client updates, Web installation and local sharing settings directly on the intended computer. For a remote session export, use `dima share connect <address> -- session export <session-id> --format json`.

For clients using the shared byte stream directly, keep a Windows RPC open until its reply has arrived. Ending input closes that target named pipe in both directions. On a Windows keyboard computer, the proxy delivers the final reply and closes its local RPC pipe when the target stream ends. POSIX sockets and the TCP UI return stream can close their write side and continue reading.
