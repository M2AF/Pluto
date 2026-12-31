# Pluto

A browser with no toolbar, for Windows and Ubuntu. The page fills the window; move the pointer
to the top edge and separate glass islands drop in: navigation, new tab, Tabs, address,
Magic Guard, passwords, extensions, downloads and the window buttons.

The shell is Rust. On Windows it is Win32, and pages render in Microsoft Edge
WebView2; see [Linux](#linux) for the other half.

## Install (Windows)

Download `Pluto.exe` from the
[releases page](https://github.com/M2AF/Pluto/releases) and run it; there is no
installer. It needs the
[Microsoft Edge WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/),
which Windows 11 already has. The file is not signed, so Windows may warn before
the first start.

On Ubuntu, install the `.deb` that [Linux](#linux) describes how to build.
On Fedora and Bazzite, install the RPM that `bash linux/package-rpm.sh` makes (Bazzite:
`rpm-ostree install ./pluto-<version>-1.x86_64.rpm`, then restart). A newer one is
installed by hand.

Good to know: text typed into the address island that is not an address is sent to
ChainLens search (`chainlensnft.info`). Any other engine can be set; see
[Layout](#layout).

## Build

```powershell
cargo build --release      # target\release\pluto.exe, one self-contained file
pwsh tools/release.ps1     # the same for publishing, with the licences beside it
cargo test                 # unit tests
npm install                # once, for the end-to-end test
cargo build; npm run e2e   # drives the real app
```

## Using it

- **Reveal**: pointer to the top edge. Islands leave half a second after it does.
- **Tabs** and **Magic Guard** open on hover; click the address to edit it.
- **Move the window**: drag the strip around the islands, or an island itself.
  Double-click the strip to maximize.
- **Scrollbars** stay hidden. On Windows a page's appears while scrolling or with
  the pointer at the right edge.
- Ctrl+T new tab, Ctrl+W close, Ctrl+Shift+T reopen, Ctrl+Tab and Ctrl+1–9
  switch, Ctrl+L address, F11 fullscreen.

- Starting Pluto again, or opening a link from another program, adds a tab to
  the window already open for that profile.

## Updates

Shortly after starting, and once a day, Pluto asks GitHub for the latest release.
When there is a newer one a green dot appears on **Tabs**, with a button in its
dropdown, and a card at the top of the window offers the same; **Later** hides the
card until the next check. One click downloads it, a second restarts Pluto with
the same tabs. If you just close Pluto, the next start is the new version, without
them. "Check for updates" is in the Tabs dropdown too.

- The download must match the SHA-256 checksum GitHub publishes for it. It then
  takes the place of the running program, wherever that is; `Pluto.exe.old` is
  left beside it until the next start.
- On Linux the system's package manager installs it and asks for an
  administrator's password. That needs a Pluto that was installed as a package,
  and a release that has one.
- Nothing is downloaded without a click. `"checkForUpdates": false` in
  `settings.json` stops the automatic question too.

To publish one, raise the version in `Cargo.toml`, `app.rc` and `app.manifest`,
then run `pwsh tools/release.ps1` and attach the files in `target/dist` to a
GitHub release tagged `v<version>`. The program must be named `Pluto.exe`. For
Linux raise the version in `linux/app/Cargo.toml` as well, and attach the
`pluto_<version>_amd64.deb` that `linux/package.sh` makes, under that name.

## Downloads

The button after Extensions lists what was downloaded since Pluto started, with
progress. A file can be opened, shown in its folder or cancelled. The list opens
for a moment when a download starts, and the button shows a tick when one ends.

- **Review** (Windows) appears when the engine doubts a file, as it does for most little-known
  programs. It opens the engine's own window, the only place to keep or delete it.
- A download goes on when its tab is closed, but not when Pluto is.

## Sleeping tabs

On Windows a tab out of sight for five minutes is suspended: its scripts stop and Windows
can reclaim its memory. Opening it wakes it as it was, without a reload. The same
goes for the tab on screen while the window is minimized.

After an hour out of sight its page is closed, which frees nearly all it used.
The tab stays in the list and loads its address again when opened. Its back
history, scroll position and anything the site kept only for that tab
(`sessionStorage`) are gone.

- **Staying awake**: tabs that are loading, downloading, or made a sound in the
  last five minutes, and every tab of a site allowed to use the microphone or
  camera (WebView2 would freeze even a call in progress). On Linux also tabs that
  another tab opened or that opened one.
- **Never closed, only asleep**: tabs with something typed into the page or an
  embedded frame used since it loaded, extension pages and local files.
- **While asleep** a page cannot update itself or notify you.
- `sleepAfterMinutes` and `discardAfterMinutes` in `settings.json` change the
  delays; `0` turns either off. They are read at start. WebKitGTK cannot suspend a
  page, so Linux only has the second.

## Passwords

The key island lists saved logins, fills them in, and imports them.

- **Import** reads the CSV file that Brave, Chrome, Edge, Firefox, Safari,
  Bitwarden, 1Password and LastPass export, then offers to delete it. Pluto does
  not read other browsers' password stores directly: Chromium browsers encrypt
  them so that no other program can. Nothing already saved is overwritten.
- **Saving** is offered once a login seems to have worked (its password box is
  gone). **Filling** happens only when a login is picked, in the top document
  only, on the same origin or an https subdomain of the same owner.
- **Storage** is `passwords.dat`, encrypted by Windows (DPAPI) for this user
  account on this PC. Copying the file elsewhere, or an administrator resetting
  the Windows password, makes it unreadable. Like any browser without a master
  password, it does not protect against programs running as the same user.
  On Linux they are kept by the desktop's keyring (Secret Service, such as GNOME
  Keyring), and nothing is saved without one.
- **Copying or showing** a password asks for Windows Hello, if it is set up, or on
  Linux for your account's password. Copies stay out of clipboard history and are
  cleared after 45 seconds.

## Extensions (Windows)

The puzzle island lists extensions, opens them, and switches them on and off.
WebView2 runs them; Pluto supplies what a toolbar would.

- **Adding**: from the Chrome Web Store (open an extension's page, then "Add this
  extension to Pluto"; the store's own button does nothing here), from Brave, Chrome,
  Edge, Vivaldi or Chromium on this PC, or from an unpacked folder. Pluto always asks first
  and says what the extension can reach. Store packages must carry a valid
  signature for the extension they claim to be.
- **Data is not copied** from other browsers. Wallets start empty and need their
  recovery phrase. Removing an extension deletes its data.
- **Trust**: an extension allowed on every website can read those pages, including
  passwords typed or filled there. Extensions cannot reach Pluto's interface or
  its saved logins.
- **Updates**: at start, at most once a day, Pluto asks Google's store about the
  extensions that came from it, which tells Google which ones are installed. An
  update that wants more access asks first.
- **Limits**: Manifest V3 only, no themes. Approval windows open as tabs. Side
  panels open as popups. An extension cannot bring another tab to the front. There are no toolbar badges or extension shortcuts, and
  extensions that rely on the `activeTab` permission alone may not reach the page.

## AI agents

Claude, Codex and other programs that speak
[MCP](https://modelcontextprotocol.io) can use Pluto. It is off until you choose
**Let AI agents use Pluto** at the bottom of the Tabs dropdown. An island then
appears; **Copy for Claude** or **Copy for Codex** there copies the command that
sets the program up, to run once in a terminal. Others need `pluto --mcp`.

What they can do:

- **Read and act**: open tabs, read a page as text or a picture, click, type,
  choose, scroll, wait for something to appear or change. Each step answers with
  what it changed.
- **Developer tools**: console, requests with their answers, running code, phone
  and dark mode, slow network, and performance traces. For you, F12.
- **Tasks** they did once can be saved, repeated with other values, and run
  elsewhere as Playwright tests.
- **Research** notes keep each claim with a quote Pluto found on the page, its
  address, the time and a picture.
- Four ready-made prompts: test an app, find how a site gets its data, research
  a question, and do a chore on the web up to the last step.

What keeps you in charge:

- They work in tabs of their own with separate cookies, so signed in nowhere. A
  tab of yours is theirs only after **Share this tab with them**, and only while it
  stays on that site.
- Reading a site needs no permission. Clicking and typing is asked about once per
  site, code and traffic separately. Buying, sending, deleting, agreeing and
  uploading are asked about each time, except on your own machine (`localhost`).
- A card shows what an agent is doing, with Pause, Take over and Stop, and what it
  is about to use is outlined. When it works out of sight the strip at the top
  edge turns lime.
- They can ask you to take over, for a CAPTCHA say. They can have a saved login
  filled in, after you allow it and prove it is you; the developer tools and
  screenshots then stay off until the next page, so they do not see the password.
- Every call is in `Agents/log.txt` in the data folder, without what was typed.
  Saved tasks do hold what was typed, except in password boxes.

When the agent also controls the screen Pluto is on, as in a virtual machine, it
could answer Pluto's questions itself. For that case `"agentsAskInApp": true` in
`settings.json` has the agent's program put them to you (MCP elicitation) as well as
the card. It is off and has no switch: on your own desktop it would let a program say
yes for you.

Know the limits:

- Pluto recognises a risky button by its words, in six languages, and by the form
  around it. A page can mislabel its buttons. An agent allowed to run code on a
  site can do anything there without pressing one, so allow that only where
  nothing is at stake.
- A page can try to talk an agent into something. Pluto marks page text as such,
  but what an agent makes of it is up to the agent.
- What an agent reads goes to whoever runs its model.
- Frames from other sites are only seen in pictures. Stop holds for one run of
  the agent's program; the switch holds for all.
- On Linux, WebKitGTK has no developer tools a program can use without opening
  them to all others, so Pluto does the work with a script the page cannot see.
  Pages can tell its clicks from yours, and a few ignore them. Frames from other
  sites cannot be clicked, menus that open by hovering alone stay shut, `emulate`
  only changes the size, and there are no performance traces.

## Default browser

"Make Pluto the default browser", at the bottom of the Tabs dropdown, registers
the running `pluto.exe` and opens its page in Windows Settings, where Windows
requires the user to confirm. Click it again after moving the file. On Linux it
needs the installed package, and takes effect at once.

## Magic Guard

Blocks ads and trackers with Brave's `adblock` engine and the EasyList and
EasyPrivacy lists, and warns about known phishing sites. It can be switched off
everywhere or for one exact host. It began in the
[Magic Money wallet](https://github.com/M2AF/Magic-Money-Wallet).

The lists in `assets/magic-guard` are compiled in and only change with a new
version of Pluto. To update them, download both from the addresses in
`manifest.json`, correct that file and rebuild. Exceptions for sites the lists
break go in `magicmoney-unbreak.txt`. Limits of WebView2:

- a blocked request is answered with an empty 403 instead of being cancelled
- WebSocket connections are not reported, so they are not filtered
- the requesting frame is not reported; the referrer, then the tab, is used

## Layout

| File | Role |
|---|---|
| `src/window.rs` | borderless window, dragging and snapping, mouse/cursor/drop routing |
| `src/app.rs` | tabs, commands, WebView2 events |
| `src/glass.rs` | composition tree and the native blur behind each island |
| `src/app/sleep.rs` | putting idle tabs to sleep, closing and reopening unused ones |
| `src/guard.rs` | Magic Guard |
| `src/vault.rs` | saved logins: encryption, site matching, CSV import |
| `src/app/logins.rs`, `ui/page-*.js` | offering to save, filling, copying; the scripts that run in pages |
| `src/extensions.rs` | extension packages: download, signature, unpacking, other browsers |
| `src/app/extensions.rs`, `src/popup.rs`, `ui/popup-*.js` | adding, updating and removing extensions; their buttons and popups |
| `src/app/downloads.rs` | the Downloads list |
| `src/release.rs`, `src/update.rs`, `src/app/update.rs` | finding, checking and installing a new version; its button and the restart |
| `src/mcp.rs`, `src/mcp/` | `pluto --mcp`: the protocol, tool descriptions and prompts |
| `src/pipe.rs`, `src/task.rs` | the private pipe to the running Pluto; async work on the UI thread |
| `src/app/agent.rs`, `src/app/agent/`, `ui/agent-page.js` | AI agents: permissions, the card, reading and acting, developer tools, tasks |
| `src/net.rs` | downloads and checksums |
| `src/system.rs` | single instance, default browser, Windows Hello, clipboard, file picker |
| `src/address.rs`, `src/store.rs` | address or search; settings and recent sites |
| `src/start.rs`, `ui/backgrounds/` | new tab page; its backgrounds, one picked at random (WebP, quality 90; list new ones in `start.rs`) |
| `ui/` | island UI and start page |

Data lives in `%LOCALAPPDATA%\Pluto` (`PLUTO_DATA` overrides).
`settings.json` there has `searchUrl`, ChainLens search by default; any
`https://…%s` address works.

Not built yet on Windows: touch panning, screen-reader exposure of pages, an
installer, password export and sync, passkeys, one-time codes, and logins inside
frames. Not on Linux: extensions, which WebKitGTK gives Pluto no way to install,
and logins inside frames. On either: session restore, wallet connection, Tor.

## Linux

GTK 4 draws the window and islands, WebKitGTK draws pages. One package runs on
Ubuntu 24.04 and newer, WSL included. Building needs only Docker, from a Linux
or WSL shell:

```bash
linux/dev.sh linux/package.sh                              # pluto_<version>_amd64.deb
linux/dev.sh cargo build -p pluto-linux -p pluto-guard     # debug build
linux/dev.sh cargo test -p pluto-linux -p pluto-guard
linux/dev.sh python3 linux/test/e2e.py                     # after a debug build
linux/dev.sh python3 linux/test/agents.py                  # agents, passwords, downloads, updates
```

- **Always show the bar**: a switch at the bottom of the Tabs dropdown, or
  `pluto --show-bar` for one run. The page then starts below the islands, which
  suits anything that works from screenshots.
- **Magic Guard** runs as a WebKit plugin (`linux/guard-plugin`) inside each page
  process, using `src/guard.rs`. It knows the requesting frame and covers
  workers. Addresses are counted once per page. WebSockets are not reported.
- On a screen no larger than its default window (1280 × 800) Pluto starts maximized.
- Without a GPU Pluto uses GTK's `cairo` renderer; set `GSK_RENDERER` to override.
- Requests for camera, microphone, location and notifications are refused.
- Data lives in `~/.local/share/pluto` and `~/.cache/pluto`.

| File | Role |
|---|---|
| `linux/app/src/stage.rs` | page, floating layers and the blur behind them |
| `linux/app/src/chrome.rs`, `style.css`, `icon.rs` | island widgets and look |
| `linux/app/src/app.rs` | tabs, behaviour, WebKit events |
| `linux/app/src/engine.rs`, `page.js`, `console.js` | what AI agents need from WebKit: reading and working pages, recording requests |
| `linux/app/src/pipe.rs`, `agent_ui.rs` | the private socket to the running Pluto; the agents' panel and card |
| `linux/app/src/logins.rs`, `keyring.rs` | the password panel; the desktop's keyring |
| `linux/app/src/downloads.rs`, `updates.rs`, `sleep.rs` | downloads; updates and default browser; closing unused tabs |
| `linux/deb/` | desktop entry, the AppArmor rule WebKit's sandbox needs, and the question that proves it is you |

## Licence

Pluto is under the [MIT licence](LICENSE). It includes work under other licences,
the filter lists among them: see [NOTICES](assets/NOTICES.md) and
[THIRD-PARTY-LICENSES](THIRD-PARTY-LICENSES.txt).

## Terms of Service

By viewing, downloading, testing, or using this software or repository, you agree to the [Reciprocal Terms of Service and Content License Agreement](TERMS_OF_SERVICE.md).
