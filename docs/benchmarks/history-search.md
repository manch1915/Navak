# Finding a message in local history

We searched for the word `orchardmarker` in 32 local transcripts, once through Navak's persistent index and once by scanning the JSONL files with ripgrep. [ripgrep](https://github.com/BurntSushi/ripgrep)

Navak 0.1.1 found the four matches in a median of **26.75 ms** with its index ready. Ripgrep 16.0.0 found them in **27.07 ms** by reading the files. Each command ran 12 times. The index was ready after 371 ms and occupied 154,716 bytes. [Timings and executable hashes](history-search-windows.json) · [Release build](https://github.com/manch1915/Navak/actions/runs/50449167342/job/155663148612)

## What the two commands do

The fixture contains 2,048 synthetic Codex messages in 32 JSONL files (1,373,944 bytes). Each message repeats the same short sentence and has a row number. Four messages from four different conversations also contain the marker. After every query, the script checks the number of hits, their conversation IDs and their exact byte offsets. A history with varied prose, long tool output or images can produce a different index size and different timings.

| | Navak | ripgrep |
| --- | --- | --- |
| Query | `navak search --json orchardmarker` | `rg --no-config --json -F -w orchardmarker <transcript-directory>` |
| Before timed queries | A separate engine process has indexed all 2,048 messages. | Reads the fixture files directly. |
| Output | Matching conversation IDs, excerpts and locations. | Matching file paths, lines and byte locations. |

Both commands run from a fresh client process on each query. The timer starts immediately before launching the client and stops after it exits and the script has received its output. This includes process startup, Navak's round trip to its engine, searching and writing the results. Parsing and validating the output happen after the timer stops.

The script warms each command once, then takes 12 measurements per command. It alternates which command runs first. A separate timer records when the Navak index becomes ready, starting with the first search against a running engine. The script checks readiness at intervals of at least 250 ms, so this figure includes the wait until readiness is observed. The index size is the sum of file lengths in the index directory.

The times apply to this word and corpus on one Windows machine. Navak can filter by tool name and return a redacted excerpt. Searching the raw JSON also covers metadata outside Navak's index. The marker appears only in searchable message text.

## Reproduce the run

The release workflow uses the optimized `navak.exe` and `navak-engine.exe` from the Windows x64 package. It downloads the upstream `ripgrep-16.0.0-x86_64-pc-windows-msvc.zip` and checks its SHA-256 before running `rg.exe`. The archive hash is `f418ae83e63046a94a7b5f3a44bf3a169f66e689164856ecee02547131c73931`. [ripgrep 16.0.0 release](https://github.com/BurntSushi/ripgrep/releases/tag/16.0.0) · [Release workflow](../../.github/workflows/release.yml)

Use Windows x64 and Node.js 22 or later. Keep the Navak client and engine together. Run from the repository root in PowerShell, substituting paths to the extracted executables.

```powershell
node scripts/compare-history-search.mjs 'C:\Tools\Navak\navak.exe' 'C:\Tools\ripgrep\rg.exe'
```

For a development check, build with `cargo build --locked --bin navak --bin navak-engine` and pass `.\target\debug\navak.exe` instead. Cargo's development profile and the optimized release package can produce different timings.

The script creates disposable transcripts, a profile and a named pipe. It keeps the window, tray and notifications closed, points both agent lookups at a missing file, and stops its own engine at the end. The output includes every timing sample and a SHA-256 hash for each executable. [Benchmark script](../../scripts/compare-history-search.mjs)
