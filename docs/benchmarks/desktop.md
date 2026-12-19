# Desktop memory, startup and download size

## First Windows release candidate

Navak 0.1.1 opened an empty workspace connected to its engine on three Windows Server 2025 VMs. Codex CLI was installed and available. No agent turn was running. The first launch used a new profile. The relaunch used the same profile after the previous process tree had exited. Each memory figure is a median across three VMs, with three idle samples per launch.

| Windows measurement | First launch | Relaunch |
| --- | ---: | ---: |
| Private working set, window and engine | 32.70 MiB | 32.38 MiB |
| Combined working set, including shared pages | 92.60 MiB | 91.56 MiB |
| Private commit | 44.95 MiB | 45.36 MiB |
| First visible window | 69 ms | 60 ms |
| First response to a Windows message | 73 ms | 61 ms |

Ten seconds after the first window closed, the engine remained available and its private working set was 11.64 MiB. The two installers and one portable executable in the table below use different packaging formats. The extracted size covers the application files. [Per-process observations and build identifiers](windows-navak-rc.json) · [Windows run](https://github.com/manch1915/Navak/actions/runs/50423049306)

| Client and version | Windows download | Extracted application |
| --- | ---: | ---: |
| Navak 0.1.1 candidate, Setup EXE | 57,581,220 B | 126,341,852 B |
| Codex Monitor 0.7.67, MSI | 15,917,056 B | 42,153,984 B |
| OpenCodexUI 1.16.0, portable EXE | 246,888,565 B | 1,115,003,025 B |

The observer reached Navak's workspace and OpenCodexUI's welcome screen. OpenCodexUI's welcome screen used 203.33 MiB of private RAM across three launches. A path-handling error stopped the observer before it launched Codex Monitor. The three VMs used two processor models. This run provides no three-way workspace comparison. [Codex Monitor release](https://github.com/Dimillian/CodexMonitor/releases/tag/v0.7.67) · [OpenCodexUI release](https://github.com/akerfourn/OpenCodexUI/releases/tag/v1.16.0)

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

The next candidate will extend the terminal check to send the same 50 MiB file through both Windows pseudoconsoles with two producers. A writer feeds the file in 25 KiB blocks, matching the workload used to set the time limits. Each backend must show the last line, return exit code zero and finish within its budget. The limits for system and bundled ConPTY are 60 and 15 seconds in release builds, or 180 and 90 seconds in debug builds.

In the extended check, the Windows shell command `cmd /d /c type` runs against the same file. The test measures this workload twice on each backend, once in Navak and once with Windows delivering output directly to a reader. Both must finish and deliver the end marker. If the Windows control meets the time limit, Navak must meet it too. If Windows exceeds it, the report records both elapsed times and flags the original limit as missed wherever that occurred.

On a busy Windows 10 development machine, the bundled Windows control alone took 106.9 seconds to deliver the file. The first hosted release candidate also missed the original shell limits on Windows Server 2022. These timings describe terminal output. The desktop memory and startup measurements use a separate workload. [Test](../../crates/navak-term/tests/conpty.rs) · [Reproduction script](../../scripts/check-conpty-throughput.ps1)
