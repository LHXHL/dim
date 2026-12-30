# Dim

Dim is a Rust coding agent with a terminal scrollback interface.

Install the beta release with Node.js `^22.19.0 || >=23.11.0` and optional dependencies enabled:

```sh
npm install -g dimcode@beta
dim
```

The `beta` dist-tag distributes the Rust CLI (`dim` and `dimcode`), using `~/.dimcode` by default. `dimcode@latest` currently remains on the earlier v2 TypeScript CLI (`0.5.38`) until the stable release. Existing v2 sessions and settings under `~/.dimcode/v2` or `~/.dim/v2` stay untouched until you import them with `dimcode migration`. Alpha installations (`dimcode-alpha`, `dima`, `~/.dimcode-alpha`) remain isolated and do not automatically migrate to `~/.dimcode`.

The platform package contains the native CLI and App Server; installation does not download executables or run install scripts.

Use `dim --help` for configuration and session commands. Platform packages are built for macOS arm64/x64, Linux arm64/x64 and Windows arm64/x64. Availability depends on verified release artifacts.

TypeScript plugins can import named-service types with
`import type { PluginFiles, Settings, Sessions, ProviderService, ToolRegistry, SessionMethods, GuideEntries } from 'dimcode/plugin'`.
See the [plugin authoring skill](https://github.com/arcships/dim/blob/main/runtime/plugins/plugin-authoring/skills/plugin-authoring/SKILL.md).
The type-only entry adds no runtime code or plugin registration.

The root `LICENSE` contains the MIT license text for both Dim's original source and Aimux (copyright 2026 arcships). See `NOTICE` for distribution attribution. Native platform packages include `licenses/RUST-THIRD-PARTY-NOTICES.txt` and terminal library licenses under `licenses/grok-build/`. The optional `dimcode-web` package includes `web/THIRD-PARTY-NOTICES.txt`, covering its JavaScript dependencies and Geist fonts under their own licenses. Bundled plugins retain the license files supplied by their npm packages.

## Client UI extensions

`dimcode/ui` exports browser types only. UI packages bundle their own runtime and
export `mount(ShadowRoot, context)` with a cleanup function. The host supplies
only declared capabilities and Session methods bound to the selected Session and
branch. See [Clients and interaction](https://github.com/arcships/dim/blob/main/docs/requirements/clients-and-interaction.md#2-web-workspace-timeline-ui-and-client-ui-extensions) and
[HTML, CSS and JavaScript example](https://github.com/arcships/dim/blob/main/examples/ui-extensions/README.md).
