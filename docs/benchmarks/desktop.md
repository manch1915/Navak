# Desktop memory, startup and download size

## Empty Windows workspaces in 0.1.1

Five disposable Windows Server 2025 VMs ran each client separately. Four VMs returned usable measurements for all three clients with an empty workspace on screen. The full process tree was included and no agent turn was running. OpenCodexUI completed its ordinary Start screen during setup and then started a fresh process for this measurement.

| Client | Private RAM, median (range) | Combined working set, median (range) | Private commit, median |
| --- | ---: | ---: | ---: |
| Navak 0.1.1 | **32.46 MiB** (31.94–32.89) | 95.57 MiB (94.96–95.97) | 45.79 MiB |
| Codex Monitor 0.7.67 | 103.21 MiB (101.25–104.23) | 392.85 MiB (389.90–396.31) | 143.38 MiB |
| OpenCodexUI 1.16.0 | 197.90 MiB (197.16–200.22) | 480.20 MiB (478.10–482.65) | 274.45 MiB |

The observer excluded the Codex Monitor reading on VM 4 because it found a relevant process outside the confirmed tree. All five VMs qualified for a two-client comparison of Navak and OpenCodexUI. Their median private working sets were 32.05 and 198.20 MiB respectively. The table above uses the same four machines for every row. [Measurements and per-process samples](windows-0.1.1.json) · [Jobs and window captures](https://github.com/manch1915/Navak/actions/runs/50449167342)

On the four shared VMs, the median time to a visible window was 74.5 ms for Navak and 73 ms for Codex Monitor. The first response to a Windows message took 86 and 609 ms respectively. These timings end before a user sends a prompt. OpenCodexUI's prepared workspace run has no comparable startup time.

Ten seconds after a normal close, Navak's engine used 11.64 MiB of private RAM, Codex Monitor had exited, and OpenCodexUI retained six processes using a median of 200.52 MiB. Client behavior after closing the window is part of the result.

| Windows download | Download bytes | Extracted application bytes |
| --- | ---: | ---: |
| Navak 0.1.1, Setup EXE | 57,581,127 | 126,342,364 |
| Codex Monitor 0.7.67, MSI | 15,917,056 | 42,153,984 |
| OpenCodexUI 1.16.0, portable EXE | 246,888,565 | 1,115,003,025 |

Earlier builds and private-desktop measurements are available separately. [First candidate](windows-navak-rc.json) · [Private desktop](windows-desktop.json) · [Earlier workspace comparison](windows-workspaces.json)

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

The observer collects three idle samples per launch on each disposable Windows VM. The 0.1.1 comparison used the VM's interactive desktop so that WebView2 could render the workspace. The first trial starts with a new profile. A relaunch follows a normal close using the same profile when the program supports that sequence. The operating system and filesystem cache may already be warm.

Every client receives the same standalone Codex CLI 0.177.4 and Git for Windows on its process search path. Each receives a fresh profile without a signed-in account. The samples include an agent process whenever a client starts one. [Pinned Codex release](https://github.com/openai/codex/releases/tag/rust-v0.177.4)

After the close request completes, the observer records any remaining processes at 2, 5 and 10 seconds. A clean exit with no remaining processes counts as zero. A window that stays in the tray, an engine that remains running and a complete exit are reported as different states. Before a relaunch the observer closes the remaining processes in its Windows Job. The next launch uses the same profile and starts a fresh process tree.

Compare like screens within each runner. An error, a required sign-in or an onboarding screen does not stand in for a ready workspace. Report the number of matched runners beside a median and keep the remaining observations with their reasons. Running an agent turn or opening a web preview is a separate workload.

The Windows release workflow supplies Navak's exact package. The same test can run again against a published tag. The artifacts contain per-process measurements, environment details and window captures for checking the state. [Workflow](../../.github/workflows/desktop-benchmarks.yml) · [Measurement scripts](../../bench/windows)

### Terminal output

The terminal check sends the same 50 MiB file through both Windows pseudoconsoles with two producers. A writer feeds the file in 25 KiB blocks, matching the workload used to set the time limits. Each backend must show the last line, return exit code zero and finish within its budget. The limits for system and bundled ConPTY are 60 and 15 seconds in release builds, or 180 and 90 seconds in debug builds.

The Windows shell command `cmd /d /c type` runs against the same file. The test measures this workload twice on each backend, once in Navak and once with Windows delivering output directly to a reader. Both must finish successfully and deliver the end marker.

For the release build on system ConPTY, the separate **System cmd type** CI check reports both times and warns whenever Navak takes 60 seconds or longer. This timing target is advisory. Missing measurements, incomplete output, failed processes and missed batched-write budgets still fail CI. The debug and bundled shell tests enforce their time limits whenever the Windows control meets them. [Roadmap](../../ROADMAP.md#memory-and-responsiveness) · [CI runs](https://github.com/manch1915/Navak/actions/workflows/ci.yml)

On Windows Server 2022, the release build handled the batched writes in 18.20 seconds with system ConPTY and 0.77 seconds with bundled ConPTY. In the shell test, the direct system reader took 58.92 seconds and Navak took 61.65 seconds. Navak missed the 60-second budget. On a second runner with the same build, the system reader took 95.36 seconds and Navak took 92.61 seconds. The last line arrived in both runs. The original shell time limit has not been demonstrated consistently. [First run](https://github.com/manch1915/Navak/actions/runs/50436703198/job/155622949773) · [Repeat](https://github.com/manch1915/Navak/actions/runs/50436703198/job/155632864839)

On a busy Windows 10 development machine, the bundled Windows control alone took 106.9 seconds to deliver the file. The first hosted release candidate also missed the original shell limits on Windows Server 2022. These timings describe terminal output. The desktop memory and startup measurements use a separate workload. [Test](../../crates/navak-term/tests/conpty.rs) · [Reproduction script](../../scripts/check-conpty-throughput.ps1)

The final 0.1.1 package source delivered the complete batched stream in 18.06 seconds with system ConPTY and 0.87 seconds with bundled ConPTY. For the system shell workload, Windows alone took 58.175 seconds and Navak took 61.003 seconds, exceeding the 60-second budget. [Final release-profile check](https://github.com/manch1915/Navak/actions/runs/50449121953/job/155663014483)
