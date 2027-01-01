# Performance

Measured, not claimed. Numbers come from GitHub Actions runners with software
rendering and no GPU, so they compare one build to another — they are not what a
user with hardware acceleration sees.

## Method

`scripts/measure.sh` and `scripts/measure.ps1` launch the browser, wait five
seconds, then sample over a fixed window:

* resident memory summed over the **whole process tree** (WebView2 and WebKitGTK
  both run renderer and network processes as children; sampling only the parent
  once reported 17 MB for a 300 MB browser);
* idle CPU from two CPU-time samples five seconds apart, with no interaction;
* startup as logged by the browser itself, from process start to the first
  completed load (`startup_ms`).

## 0.2.5 (`development`)

The 0.2.5 change set is UI/security/setup only; no engine or measurement-path
change. Fresh CI measurements from the 0.2.5 run are attached to the QA workflow
artifacts (`measure-linux.txt`, `measure-windows.txt`). The baseline below still
describes the runner conditions and should be read with the caveats unchanged.

## 0.2.0 beta (baseline)

| Linux (ubuntu-22.04) | Windows (windows-2022) |
| --- | --- |
| Processes | 3 | 8 |
| Memory, whole tree | 474 MB | 306–313 MB |
| Memory drift over 5 s | none | +7 MB |
| Idle CPU | ~0.4 % of one core | ~1.9 % of one core |
| Startup | 1.9 s | 7.8 s |
| Binary size | see release asset | 1.13 MB |

## Chrome comparison on one Windows 11 laptop (2027-01-01)

Chrome 159 and Peramban Web on WebView2 159, both with empty profiles and default
settings: tracker blocking on and ad blocking off in Peramban Web, **no blocker at
all** in Chrome. The two browsers ran side by side; the
same ten sites were opened about four seconds apart, left for 15 s, then sampled
for 24 s over the whole process tree. Average of three rounds:

| | Chrome | Peramban Web |
| --- | --- | --- |
| Private working set, 1 tab (detik.com) | 1,036 MB | 399 MB |
| Private working set, 10 tabs | 2,628 MB | 912 MB |
| Committed private memory, 10 tabs | 3,206 MB | 1,710 MB |
| CPU, 10 idle tabs (% of one core) | 15 | 3.6 |
| Processes, 10 tabs | 61 | 23 |

Sites: detik, Kompas, CNN, BBC, The Guardian, Wikipedia, GitHub, MDN, the Rust
book, W3Schools. Half are ad-heavy news sites, which favours built-in tracker blocking.
Suspended tabs are also trimmed out of the working set, so committed memory
(-47 %) is the more careful comparison than working set (-65 %). The effects of
the blocker and of tab suspension were not measured separately.

A single YouTube video at 720p came out level (two rounds, separate runs):
718 MB for Chrome against 745 MB, and 28 % against 30 % of one core.

## Tab memory saver (0.3.0 post-release)

Inactive tabs no longer keep a full renderer resident forever:

* **Windows (WebView2):** hidden tabs get `MemoryUsageTargetLevel = Low` and are
  suspended with `TrySuspend`; selecting a tab resumes it and restores Normal.
* **Linux (WebKitGTK):** inactive tabs stay loaded. Swapping them for
  `about:blank` lost form input, scroll position, audio and history, so it was
  removed. The default cache model is `DocumentViewer`; `RUSTCHROME_CACHE=browser` restores `WebBrowser`.

These reduce summed tree memory with multiple open tabs; the figures in the
tables above are still single-page baselines until a multi-tab CI measurement is
added.

## How to read that

* **Summed RSS overcounts.** Shared libraries and shared heap are counted once per
  process. Proportional set size would be the honest metric and is not easy to get
  on either platform, so these are upper bounds.
* **The Linux number includes a real page** (the start page), not a blank window.
* **Windows startup is dominated by cold WebView2 initialisation** on a CI VM with
  no profile. It is the number we have, and it is not good.
* Both runs are CPU-rendered; hardware compositing is untested.

## What is not measured yet

* Multiple tabs in CI, on Linux, or against a Chrome that has an ad blocker.
* Long sessions: memory is sampled for ten seconds, not hours.
* Page-load performance versus other browsers (no harness, and a fair comparison
  would need the same engine anyway).

## Rules for future work

Measure before optimising, keep the harness honest (whole tree, fixed window,
same runner), and never trade a privacy or security setting for a benchmark. The
summed-tree correction above is the reason this document exists: the earlier
17 MB figure would have been a lie told with a straight face.
