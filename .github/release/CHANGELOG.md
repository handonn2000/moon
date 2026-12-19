# Moon changelog

Moon's desktop manifest starts at version 0.1.0. See [NOTICE](../../NOTICE) for the source history.

## Unreleased

- Improved Home: recent projects form a constellation joined by dotted lines with branch, last-opened time and pending review under each star, the RECENT list shows the same projects, AGENTS shows each agent's real status such as Sign in, and the actions add Clone repository, New file and an import from VS Code or Cursor. Empty panels and Home with no projects use the new moon illustrations.
- Improved first-run setup: a moonlit art column with orbiting satellites, a five-phase moon stepper with Back, Skip setup and Continue ↵, a Moonrise welcome, theme cards with live previews, Match macOS appearance and editor font size, a Keymap step that finds VS Code, Cursor, Zed, JetBrains and Sublime Text, agent cards with status pills and Sign in or How to install, and a full-window First light where ready agents dock on the orbit.
- Improved the startup splash: a soft moonrise with a radial glow and horizon, a phase line that names the real startup step, slow-start and startup-error states with Show log, safe mode and Quit, a crossfade into the workspace, and artwork for Daymoon and Eclipse. Added `--safe-mode` to start without extensions.
- Improved the title bar and empty pane with the theme-aware small Moon mark, and widened the default sidebar to 320px.
- Improved Moon controls, Home, empty panels, review actions, agent tab markers, and the app icon.
- Fixed the install script when a release only published per-platform SHA-256 checksums, and updated the Homebrew cask to 0.2.0.
- Improved updates: Moon now checks for, downloads and installs new releases automatically, and confirms when you already have the latest version.

## 0.2.0 - 2026-12-18

- Added agent review with per-hunk diffs, reversible accept/reject actions, feedback, and commit safeguards.
- Added the Orbit rail, inline Ask hand-off, session modes, and agent labels at the last edited line.
- Added the Grok agent provider and routed every provider through a shared permission gate.
- Added the Home window, five-step first run, unified Moon Bar, Night mode, and startup splash.
- Added the notification hub with channel routing, sounds, and actionable prompts.
- Improved accessibility for agent activity and review, including Reduce Motion and Increase Contrast defaults.
- Added Vietnamese locale support and lunar-phase progress indicators themed with Moon colors.
- Verified updates with Moon's own minisign signatures and shipped `install.sh` plus a Homebrew cask recipe.
- Improved the project README for contributors, leading with native performance and the plugin kernel.


## 0.1.0

- Added project onboarding, recent workspaces and agent availability checks.

- Added the Moon desktop identity, themes, and command-line launcher.
- Added the Standard, Minimal, and Creator desktop profiles.
- Set automatic app updates to off by default.
