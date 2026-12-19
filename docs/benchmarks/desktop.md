# Desktop memory, startup and download size

## Idle Windows workspaces

The same Windows x64 package of Navak 0.1.1 ran alongside Codex Monitor 0.7.67 and OpenCodexUI 1.16.0 on disposable Windows Server 2025 VMs. Each client ran separately with its workspace on screen and no agent turn running. OpenCodexUI completed its ordinary Start screen before measurement. The observer verified the process trees and captured the windows. Each table row uses only machines with valid results for both clients.

| Paired runs | VMs | Navak private RAM | Other client private RAM | Combined working set, Navak / other |
| --- | ---: | ---: | ---: | ---: |
| Navak and Codex Monitor | 3 | 32.74 MiB (32.03–32.95) | 99.63 MiB (98.09–103.44) | 95.81 / 392.82 MiB |
| Navak and OpenCodexUI | 2 | 32.74 MiB (32.73–32.74) | 199.47 MiB (197.46–201.48) | 95.79 / 484.76 MiB |

The figures are medians, with the minimum and maximum for private RAM in parentheses. On the one machine where all three observations qualified, private RAM was 32.74 MiB for Navak, 98.09 MiB for Codex Monitor and 201.48 MiB for OpenCodexUI.

On the three machines shared with Codex Monitor, the first visible window appeared after a median of 69 ms for Navak and 75 ms for Codex Monitor. The first response to a Windows message took 89 ms and 589 ms respectively. Ten seconds after normal close, Navak retained its engine at 11.69 MiB of private RAM and Codex Monitor had exited. OpenCodexUI started in an already prepared profile for its workspace measurement, so it has no comparable startup time in that row.

One machine could not fetch upstream package metadata. A process outside the verified tree prevented one Codex Monitor and two post-Start OpenCodexUI measurements from qualifying. The earlier welcome-screen results are preserved below. [Raw measurements and exclusions](windows-workspaces.json) · [Runner jobs and captures](https://github.com/manch1915/Navak/actions/runs/50446208361)

## Earlier private-desktop measurements

Navak 0.1.1 opened an empty workspace connected to its engine on five Windows Server 2025 VMs. Codex CLI was installed and available. No agent turn was running. The first launch used a new profile. The relaunch used the same profile after the previous process tree had exited. Each memory figure is a median across five VMs, with three idle samples per launch.

| Windows measurement | First launch | Relaunch |
| --- | ---: | ---: |
| Private working set, window and engine | 32.67 MiB | 32.31 MiB |
| Combined working set, including shared pages | 92.57 MiB | 91.53 MiB |
| Private commit | 45.67 MiB | 44.57 MiB |
| First visible window | 69 ms | 53 ms |
| First response to a Windows message | 103 ms | 56 ms |

Ten seconds after the first window closed, the engine remained available and its private working set was 11.67 MiB. The two installers and one portable executable in the table below use different packaging formats. The extracted size covers the application files. [Per-process observations and build identifiers](windows-desktop.json) · [Windows run](https://github.com/manch1915/Navak/actions/runs/50436708317) · [Earlier candidate](windows-navak-rc.json)

| Client and version | Windows download | Extracted application |
| --- | ---: | ---: |
| Navak 0.1.1 candidate, Setup EXE | 57,581,156 B | 126,342,364 B |
| Codex Monitor 0.7.67, MSI | 15,917,056 B | 42,153,984 B |
| OpenCodexUI 1.16.0, portable EXE | 246,888,565 B | 1,115,003,025 B |

OpenCodexUI's welcome screen used 204.54 MiB of private RAM across five launches. Codex Monitor opened a window on each VM, but the observer could not confirm that its process tree included WebView2. Its memory result is unavailable. The screen states differ, so this run supports no three-way ranking of workspace memory. [Codex Monitor release](https://github.com/Dimillian/CodexMonitor/releases/tag/v0.7.67) · [OpenCodexUI release](https://github.com/akerfourn/OpenCodexUI/releases/tag/v1.16.0)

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

The terminal check sends the same 50 MiB file through both Windows pseudoconsoles with two producers. A writer feeds the file in 25 KiB blocks, matching the workload used to set the time limits. Each backend must show the last line, return exit code zero and finish within its budget. The limits for system and bundled ConPTY are 60 and 15 seconds in release builds, or 180 and 90 seconds in debug builds.

The Windows shell command `cmd /d /c type` runs against the same file. The test measures this workload twice on each backend, once in Navak and once with Windows delivering output directly to a reader. Both must finish and deliver the end marker. If the Windows control meets the time limit, Navak must meet it too. If Windows exceeds it, the report records both elapsed times and flags the original limit as missed wherever that occurred.

On Windows Server 2022, the release build handled the batched writes in 18.20 seconds with system ConPTY and 0.77 seconds with bundled ConPTY. In the shell test, the direct system reader took 58.92 seconds and Navak took 61.65 seconds. Navak missed the 60-second budget. On a second runner with the same build, the system reader took 95.36 seconds and Navak took 92.61 seconds. The last line arrived in both runs. The original shell time limit has not been demonstrated consistently. [First run](https://github.com/manch1915/Navak/actions/runs/50436703198/job/155622949773) · [Repeat](https://github.com/manch1915/Navak/actions/runs/50436703198/job/155632864839)

On a busy Windows 10 development machine, the bundled Windows control alone took 106.9 seconds to deliver the file. The first hosted release candidate also missed the original shell limits on Windows Server 2022. These timings describe terminal output. The desktop memory and startup measurements use a separate workload. [Test](../../crates/navak-term/tests/conpty.rs) · [Reproduction script](../../scripts/check-conpty-throughput.ps1)
