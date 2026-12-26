# WellSnap

Screenshots with arrows, blur and callouts, for Windows and macOS. Website: [wellsnap.net](https://wellsnap.net/).

Press the hotkey, select an area, mark what matters and paste it into a chat. Several screenshots can be collected into a set (A, B, C...) with numbered comments and pasted into Telegram, WhatsApp, Discord, mail or a document in one go.

**По-русски:** WellSnap делает скриншоты со стрелками, размытием и нумерованными сносками. Несколько снимков с комментариями вставляются в чат одним сообщением. Программа бесплатная, без рекламы, с открытым исходным кодом. Сайт: [wellsnap.net/ru](https://wellsnap.net/ru/).

## Features

- Area selection on a frozen screen, on every monitor.
- Arrow, pencil, rectangle, marker, blur and numbered callouts with comments.
- Copy, save to a folder, or add to a set; paste a whole set with text in one step ("paste with text").
- Paste that knows the target program: an album with a caption in Telegram, attachments in chats, pictures inline in Word and mail. See the [paste targets](docs/paste-targets.md).
- Ctrl+V (Cmd+V) pastes the screenshots together with the comment text while WellSnap's copy is on the clipboard; it can be turned off.
- Pin a screenshot on top of all windows to compare it with a document; move, zoom and fade it.
- Customizable hotkeys, Russian and English interface, light and dark themes.
- Quiet automatic updates.

## Learn more

- [Keyboard shortcuts](https://wellsnap.net/keyboard-shortcuts/)
- [Blur that cannot be undone](https://wellsnap.net/blur-screenshot/)
- [Print Screen opens Snipping Tool on Windows 11: how to give the key back](https://wellsnap.net/print-screen-snipping-tool/)
- Coming from another tool: [Lightshot](https://wellsnap.net/lightshot-alternative/), [ShareX](https://wellsnap.net/sharex-alternative/), [Greenshot](https://wellsnap.net/greenshot-alternative/), [Snipping Tool](https://wellsnap.net/snipping-tool-alternative/)
- [Screenshot guides](https://wellsnap.net/guides/)

## Download

[Download for Windows and macOS](https://wellsnap.net/download/) from the website, or take an installer from the [Releases](https://github.com/hashtriton/wellsnap/releases) page. Windows 10 and 11, macOS 14 or later. The Windows installer installs for the current user and does not need administrator rights.

## Privacy

WellSnap has no accounts and uploads no screenshots. It can send crash reports (Sentry) and anonymous daily usage statistics (PostHog); both can be turned off in the installer and under Settings > Privacy, and nothing is sent before the first setup is finished. Details: [privacy policy](PRIVACY.md) ([по-русски](PRIVACY.ru.md)).

## Code signing

Releases are built from this repository by GitHub Actions ([release workflow](.github/workflows/release.yml)).

- macOS: the app is signed with a Developer ID certificate and notarized by Apple.
- Windows: the installer is not code signed yet, so SmartScreen shows "Windows protected your PC" on the first run. Click "More info", then "Run anyway".

## Build from source

Requirements: Node.js 24, Rust (stable) and the [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/) for your system.

```sh
npm ci
npm run tauri dev      # run in development
npm run tauri build    # build the installer
```

A build from source sends no crash reports or statistics: the keys are added only by the release workflow. Rust tests: `cargo test` in `src-tauri`; frontend tests: `npm test`.

### Crash diagnostics in release builds

The [release workflow](.github/workflows/release.yml) records a checksum of the JavaScript and its source maps. Only the JavaScript and debug IDs go into the app. No debug archive is published on GitHub.

To reproduce the checksum, use the same tag, Node 24 and `npm ci`. Set `WELLSNAP_SENTRY_MAPS` to a new empty directory outside the checkout. Run `npm run build` with the default output directory, then `node .github/scripts/sentry.mjs verify-js` and `node --test .github/scripts/sentry.test.mjs`. Compare the checksum with the release log before using the maps.

The optional Actions secret `SENTRY_AUTH_TOKEN` is an [organization token](https://docs.sentry.io/product/releases/setup/release-automation/github-actions/) with the `org:ci` scope. It lets the workflow upload maps and matching native debug files to the configured project. The default is `wellsnap-zw/wellsnap` on Sentry Cloud. The workflow verifies both architectures of the macOS app and the Windows EXE before finalizing the release in Sentry.

Without that token the release continues with a warning. The crash reporting settings still apply. Exact native line numbers require the PDB or dSYM from that build and cannot be recovered from a different build.

### Testing the first screenshot on macOS

Use a test account on a Mac with no prior Screen Recording grant for this build. Try the steps in both English and Russian.

1. Press the capture shortcut (default ⇧⌘2) on the welcome screen and decline access. The setup page should still show the privacy choices first in a build with telemetry. Choose Next to see the screen access instructions.
2. Try the shortcut again with the window open, then after closing it. The app should show how to open System Settings and offer a way to finish later. Saving the full screen from the menu bar should offer the same help.
3. Give WellSnap Screen Recording access, leaving Accessibility off. Return to the app, or restart it if macOS asks. No screenshot should be taken automatically. If macOS declined the capture after an earlier positive permission check, use Check access after reviewing the settings.
4. Take a screenshot, select a region, press Return with the default copy action, then paste into a document with ⌘V. Verify that the clipboard contains the selected region.

### Windows capture preview

After `npm ci`, build the isolated preview from the repository root in PowerShell.

```powershell
npm run build
cargo build --manifest-path src-tauri/Cargo.toml --locked --release --features capture-preview,tauri/custom-protocol
```

The resulting `src-tauri/target/release/wellsnap.exe` uses its own profile. Launch it to start an area capture. Launch it again within 30 seconds of finishing for a warm capture. It exits after 30 seconds with no active capture or visible windows. The preview leaves installed shortcuts, updates and login items alone.

The [Windows capture notes](docs/windows-capture.ru.md) cover the native selector, test procedure, timing boundaries and Windows-only limitations.

## License

[GNU General Public License v3.0 or later](LICENSE).
