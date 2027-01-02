# Changelog

All notable changes to this project will be documented in this file.

## [0.12.0] - 2027-01-02

### Features

- *(ui)* Add color themes with light and dark switching (#477)

### Bug Fixes

- Stale filtered rows, lost log history and other bugs, with less CPU on busy logs (#478)

## [0.11.5] - 2026-12-24

### Bug Fixes

- *(deps)* Update rust crate ansi-to-tui to v9 (#458)
- *(deps)* Update rust crate bollard to 0.22.0 (#461)

## [0.11.4] - 2026-11-26

### Features

- Print a plain table when stdout isn't a terminal (#451)
- *(actions)* Add pause and unpause container actions (#455)

### Bug Fixes

- Audit fixes across docker, core and UI/CLI (#456)
- *(release)* Build aarch64-apple-darwin on macos-15 (#457)

## [0.11.3] - 2026-11-12

### Features

- *(panes)* Turn panes on from the config file (#443)

### Bug Fixes

- *(deps)* Update rust crate sysinfo to 0.40 (#406)

## [0.11.2] - 2026-11-11

### Features

- *(logs)* Toggle dtop's timestamp and hide duplicate app timestamps (#436)
- *(logs)* Indent wrapped lines and dim repeated timestamps (#438)
- *(logs)* Search in the log view (#439)
- *(logs)* Show key hints in the log view title (#440)
- *(logs)* Clickable URLs, copy, and terminal status for the log view (#442)

### Bug Fixes

- *(docs)* Make the home page demo unselectable
- *(logs)* Expand tabs and keep JSON keys in their original order (#437)

## [0.11.1] - 2026-11-05

### Features

- *(columns)* Add a real Uptime column and keep creation time as Created (#433)

### Bug Fixes

- *(ssh)* Let SSH masters exit 30s after their last channel (and evict them in run_sh) (#432)

## [0.11.0] - 2026-11-04

### Features

- *(ui)* Set the terminal's tab title (#415)
- *(ui)* Report dtop's status to the terminal (OSC 7501) (#412)
- *(ui)* Show bulk action progress as an OSC 9;4 progress bar (#416)
- *(actions)* Copy a container's ID to the clipboard (OSC 52) (#414)
- *(ui)* Show app logos next to container names (#419)
- *(config)* Add app_logos option to turn off app logos (#420)
- Open shells and logs in Rex panes with --panes (#426)
- *(panes)* Open shells and logs in tmux panes too (#428)

### Bug Fixes

- *(hyperlinks)* Detect Rex as an OSC 8 terminal (#411)
- *(ui)* Keep the selected row readable on light themes (#417)
- *(ui)* Guard logo suffix stripping and cache logo matches (#423)
- *(ui)* Unstick bulk progress and cut per-pass status work (#422)
- *(ui)* Restore logos and tab title after a shell session (#421)
- *(deps)* Update rust crate base64 to 0.23 (#424)
- *(shell)* Close SSH masters when dtop shell fails (#431)

### Performance

- *(ui)* Draw each frame as a synchronized update (#413)

### Ci

- *(docker)* Build one platform on PRs and write the cache only from main (#425)

## [0.10.6] - 2026-11-03

### Bug Fixes

- *(icons)* Detect Rex as a terminal with built-in Nerd Font glyphs (#409)
- *(ui)* Label the creation-time column "Created" in the column and sort popups (#410)

## [0.10.5] - 2026-10-31

### Features

- *(config)* Add optional per-host `name` for display labels (#407)

### Performance

- *(logs)* Stop redrawing per log line and cache wrapped row counts (#399)

## [0.10.4] - 2026-10-17

### Features

- *(icons)* Add icons: auto to use Nerd Font icons on terminals that bundle them (#395)

## [0.10.3] - 2026-10-16

### Features

- *(ui)* Add Ports column showing published ports (#391)
- *(sort)* Order Status sort by how much attention a container needs (#392)
- *(selection)* Add p to mark the selected container's compose project (#393)
- *(actions)* Add a Details popup to the action menu (#394)

## [0.10.2] - 2026-10-15

### Features

- *(config)* Add --config option to load a config file from any path (#389)

## [0.10.1] - 2026-10-12

### Features

- *(actions)* Select containers and run actions on them in bulk (#384)

## [0.10.0] - 2026-10-11

### Features

- *(ui)* Add system stats header above the container list (#379)

### Bug Fixes

- Bugs found while testing dtop end to end in tmux (#380)

## [0.9.4] - 2026-09-26

### Features

- *(ui)* Add Image column showing the container's source image (#367)

### Ci

- *(docker)* Build without pushing on fork PRs (#368)

## [0.9.3] - 2026-09-10

### Bug Fixes

- *(ui)* Restore cursor when a filtered container reappears (#363)
- *(stats)* Retry a broken stats stream instead of leaving a container at zero (#364)

## [0.9.2] - 2026-09-06

### Features

- Support Coolify and Dozzle display labels (#360)

### Bug Fixes

- *(deps)* Update rust crate dirs to v7 (#359)

## [0.9.1] - 2026-08-30

### Features

- *(dist)* Build armv7 (32-bit ARM) release artifacts (#355)

### Bug Fixes

- *(deps)* Update rust crate self_update to v1 (#352)

## [0.9.0] - 2026-08-25

### Features

- *(docs)* Redesign site with a quieter, product-first layout (#341)
- *(ui)* Render container names as OSC 8 links to Dozzle (#349)

### Performance

- *(startup)* Render the container list without waiting on restart counts (#350)

## [0.8.0] - 2026-08-07

### Bug Fixes

- *(ssh)* Support custom ports in ssh:// host URLs (#336)

### Performance

- *(ssh)* Multiplex Docker connections over pooled SSH masters (#338)

## [0.7.12] - 2026-08-04

### Features

- Auto-reconnect to Docker daemon when connection drops (#334)

## [0.7.11] - 2026-07-27

### Features

- *(columns)* Add PIDs column showing container process count (#332)

## [0.7.10] - 2026-07-23

### Features

- Add Disk I/O monitoring with cgroups v2 fallback & persistent user preferences (#328)

### Bug Fixes

- *(stats)* Correct disk I/O extraction and follow-up cleanups (#329)

## [0.7.9] - 2026-07-10

### Features

- Docker context & unix:// socket support (#316)

### Bug Fixes

- *(deps)* Update rust crate sha2 to 0.11 (#318)

## [0.7.8] - 2026-07-08

### Features

- *(navigation)* Add PageUp/PageDown to container list (#314)

## [0.7.7] - 2026-06-05

### Refactor

- Adopt modern stdlib idioms for sorting, stats, and filters (#302)

## [0.7.6] - 2026-05-05

### Bug Fixes

- *(events)* Update container health status on all transitions (#297)

## [0.7.5] - 2026-05-05

### Bug Fixes

- *(deps)* Update rust crate bollard to 0.21.0 (#294)
- *(ui)* Show fractional GB values in format_bytes (#295) (#296)

## [0.7.4] - 2026-05-04

### Bug Fixes

- *(search)* Allow typing j/k in search input (#292)

## [0.7.3] - 2026-04-11

### Bug Fixes

- *(deps)* Update rust crate self_update to 0.44 (#275)
- *(sort)* Sort containers globally across all hosts (#281)
- Container state icon stuck in restarting after restart (#280)

## [0.7.2] - 2026-03-26

### Features

- Add restart count column to container list (#267)
- Add Compose project column (hidden by default) (#266)
- Sort selector dropdown and column key remap (#268)
- Allow sorting by all visible columns (#269)

### Bug Fixes

- *(ci)* Trigger docs deploy on Cargo.toml and CHANGELOG.md changes

## [0.7.1] - 2026-03-26

### Features

- *(docs)* Add config section and version badge to docs site
- *(docs)* Add changelog page and improve navbar navigation
- *(docs)* Link issue references to GitHub on changelog page
- *(docs)* Use config.example.yaml as source for ConfigSection (#262)
- Add column visibility selector popup (#261)

### Bug Fixes

- *(docs)* Fix deploy cancelled by PR concurrency group
- *(docs)* Fix changelog not visible on small viewports and mobile nav overflow
- Correct logo path in README after SvelteKit migration

### Refactor

- Clean up config.example.yaml with lsd-style section headers

## [0.7.0] - 2026-03-17

### Bug Fixes

- *(stats)* Subtract cache from memory usage to match docker stats (#250)
- Address code review findings across codebase (#251)

## [0.6.14] - 2026-03-14

### Bug Fixes

- *(ui)* Account for line wrapping in log view scroll calculations (#243)

## [0.6.13] - 2026-02-21

### Features

- *(ui)* Add PageUp/PageDown/Home/End key bindings for log view (#230)

## [0.6.11] - 2026-02-19

### Bug Fixes

- Prevent panics and improve keyboard handling in search mode (#224)
- *(deps)* Update rust crate timeago to 0.6 (#226)

## [0.6.8] - 2026-02-02

### Features

- Supports sort config in cli and config (#213)
- *(nix)* Add flake for running pre-built binaries and building from source (#215)

## [0.6.7] - 2025-12-14

### Features

- Adds a flag to show all containers by default (#179)
- Always sorts when showing containers (#177)

## [0.6.6] - 2025-12-04

### Features

- Adds color to help (#173)

## [0.6.5] - 2025-12-03

### Features

- Supports --filter to filter containers (#172)

## [0.6.0] - 2025-11-29

### Features

- Changes scrollback to all so that everything is loaded and adds page up and down keyboard shortcuts (#154)
- Adds pagination to logs (#158)
- Adds scrollbar to the right of log view (#159)
- Improves position of scrollbar (#163)

## [0.5.0] - 2025-11-22

### Features

- Adds exec support for shell 🎉 (#146)
- Supports nerd fonts (#148)
- Changes keyboard shortcuts to use arrow for logs and enter to show action menu (#150)

## [0.4.6] - 2025-11-22

### Features

- Enable Claude PR review with concise feedback guidelines (#138)
- Shows mem usage / limit instead of % (#143)
- Supports for ./.dtop.yml (#145)

## [0.4.5] - 2025-11-19

### Features

- Uses current timezone instead of utc (#136)

### Bug Fixes

- Removes mouse events which disabled highlighting (#135)

## [0.4.4] - 2025-11-17

### Bug Fixes

- Fixes hosts not being updated after valid connection (#126)

## [0.4.3] - 2025-11-16

### Features

- Colorizes json logs (#123)
- Improves the colors and mapping of json (#124)

### Bug Fixes

- Uses "created" instead of "uptime" for status. fixes #110 (#121)
- Remove padding around video in docs/index.html (#122)

## [0.4.2] - 2025-11-13

### Features

- Removes borders (#120)

## [0.4.1] - 2025-11-12

### Features

- Async connects to host while waiting (#118)

## [0.4.0] - 2025-11-12

### Features

- Implements search (#113)

### Bug Fixes

- *(deps)* Update rust crate tui-input to 0.14 (#116)

## [0.3.14] - 2025-11-12

### Bug Fixes

- Unify crossterm version to 0.28 (#105)
- *(deps)* Update rust crate crossterm to 0.29 (#107)
- Fixes cpu being clamped at 100% (#111)

### Chore

- Dep fix (#108)

## [0.3.13] - 2025-11-10

### Features

- Prints better errors when connection fails (#101)

## [0.3.12] - 2025-11-08

### Bug Fixes

- Fixes jellyfin logs with \r (#97)

## [0.3.11] - 2025-11-06

### Features

- Adds container actions via drop down menu (#95)
- Adds min length on name (#96)

## [0.3.10] - 2025-11-04

### Features

- Supports TLS (#84)
- Make cpu and mem responsive (#88)
- Supports mouse wheel (#89)

### Chore

- Fixes pr release  (#86)

## [0.3.9] - 2025-11-03

### Bug Fixes

- Fixes self update (#82)

## [0.3.8] - 2025-11-03

### Features

- Add vim-style j/k navigation support (#81)

## [0.3.7] - 2025-11-02

### Features

- Implements a self update feature (#77)

### Bug Fixes

- *(deps)* Update rust crate self_update to 0.42 (#78)

## [0.3.3] - 2025-11-01

### Features

- Shows stopped containers (#70)

## [0.3.1] - 2025-10-30

<!-- generated by git-cliff -->
