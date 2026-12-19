# Desktop memory, startup and download size

## Windows desktop clients

This benchmark opens the packaged Navak window and engine, Codex Monitor 0.7.67, and OpenCodexUI 1.16.0. Five fresh Windows x64 runners each run all three clients, one at a time, with a different order between runners. The two comparison packages come from their maintainers. The preparation script checks the SHA-256 of each download before extracting it. [Codex Monitor release](https://github.com/Dimillian/CodexMonitor/releases/tag/v0.7.67) · [OpenCodexUI release](https://github.com/akerfourn/OpenCodexUI/releases/tag/v1.16.0)

| Measurement | What it counts |
| --- | --- |
| Private working set | Resident pages private to the client processes. The observer adds the window, engine, renderer, GPU and helper processes that belong to that launch. |
| Private commit | Committed private memory. Some of these pages may be outside physical RAM. |
| Working set | All resident pages reported by each process. A shared page may appear in more than one process. |
| First visible window | Elapsed time from process launch until the observer detects a visible main window on the test desktop. |
| Responsive window | Elapsed time until the window responds to the observer. An onboarding screen and a usable workspace are recorded separately. |
| Download and extracted size | Bytes in the pinned installer or portable archive, and the app files after extraction. The installed Windows system and a system-provided WebView runtime are excluded from extracted size. |

The observer uses a separate desktop and collects three idle samples per launch. The first trial starts with a new profile. A relaunch follows a normal close using the same profile when the program supports that sequence. The operating system and filesystem cache may already be warm.

Every client receives the same standalone Codex CLI 0.177.4 and Git for Windows on its process search path. Each receives a fresh profile without a signed-in account. The samples include an agent process whenever a client starts one. [Pinned Codex release](https://github.com/openai/codex/releases/tag/rust-v0.177.4)

After the close request completes, the observer records any remaining processes at 2, 5 and 10 seconds. A clean exit with no remaining processes counts as zero. A window that stays in the tray, an engine that remains running and a complete exit are reported as different states. Before a relaunch the observer closes the remaining processes in its Windows Job. The next launch uses the same profile and starts a fresh process tree.

Compare like screens within each runner. An error, a required sign-in or an onboarding screen does not stand in for a ready workspace. Report the number of matched runners beside a median and keep the remaining observations with their reasons. Running an agent turn or opening a web preview is a separate workload.

The Windows release workflow supplies Navak's exact package. The same test can run again against a published tag. The artifacts contain per-process measurements, environment details and window captures for checking the state. [Workflow](../../.github/workflows/desktop-benchmarks.yml) · [Measurement scripts](../../bench/windows)

### Terminal output

The terminal has a separate throughput check. It sends 50 MB through each Windows pseudoconsole and waits for the final line and a successful child exit. The limits are 180 seconds for the system ConPTY and 90 seconds for the bundled ConPTY in a debug build, or 60 and 15 seconds in a release build.

On a Windows 10 development machine at 100% CPU with active paging, both debug runs timed out. To measure the production workload, CI runs the same test with the original limits on dedicated Windows runners. Both implementations must produce the final line. [Test and budgets](../../crates/navak-term/tests/conpty.rs) · [Reproduction script](../../scripts/check-conpty-throughput.ps1)

## Linux native window

Navak's GTK window uses Cairo by default and respects an explicit `GSK_RENDERER` setting. To choose the renderer, we measured the same optimized executable with two settings. Each launch opened an empty window and used a fresh profile. The six runs shared one 1280×1024 Xvfb display; accessibility settings were identical.

After making Cairo the application default, we rebuilt Navak and repeated three launches with ordinary GTK settings. The 481,184-byte window executable in that measurement used **63.77 MiB of private pages**, **85.38 MiB PSS** and **108.59 MiB RSS**. The median time to an X11 mapped window was **0.57 seconds** (0.52, 0.57 and 3.49 seconds across the three launches).

The locally verified Ubuntu package containing the window, CLI, engine and notices was **2,932,114 bytes** to download. Its Debian `Installed-Size` was **9,328 KiB**. GTK and the Codex CLI are separate dependencies. [Installed window](../images/linux.png)

| Renderer for the same application | Runs | Private pages | PSS | RSS | Time to mapped window |
| --- | ---: | ---: | ---: | ---: | ---: |
| Cairo (selected for Navak) | 3 | 65.45 MiB | 86.45 MiB | 109.00 MiB | 0.57 s |
| GTK's automatic selection on this display | 3 | 190.56 MiB | 211.54 MiB | 234.08 MiB | 12.50 s |

These are medians on Ubuntu 24.04 x86-64, GTK 4.14.5 and WSL2. The virtual X11 display had no DRI3 device or AT-SPI service. The observer identified the mapped window by PID and read `/proc/PID/smaps_rollup` at 3, 4 and 5 seconds. No Codex agent was running. Xvfb and D-Bus ran outside the application process tree. The host was also compiling a Windows build, so timings describe this setup. The measured window executable was 481,048 bytes. The installer additionally ships the CLI and engine and uses system GTK libraries. [Individual samples, environment and executable digest](linux-window.json)
