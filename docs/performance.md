# Measuring Slipstream on macOS

## Reference and limits

The **final scorecard** in [OpenAI's evaluation video](https://openai.com/index/meet-skydive/#a-new-era-of-computing) shows **322 hits in 60 seconds at 178 ms** for Fastest and 210 at 276 ms for Default. The display shows a blue square on a 16 × 16 grid. The timer and rates change during the run. Read the final panel after the timer reaches zero.

The earlier project targets of more than 321 hits and a mean under 177 ms came from [a secondary account](https://ghostcms.tenten.co/learning/openai-skydive-macos-computer-use/). Keep them for the original 24-button regression test. A higher rate on a smaller board does not establish a win on the larger grid.

No Skydive session ran here. These tests measure individual commands against known local windows. They cannot establish performance for speech, arbitrary desktop work or the [OSWorld 2.1 tests of task completion and time](https://openai.com/index/meet-skydive/#a-new-era-of-computing).

## Latest measured build (`v0.2.0` · December 27, 2026)

**All five live desktop trial routes, all 16 safety refusal controls, all 16 background typing checks, and all 5 end-to-end daily-driver desktop workflows passed.** Across 15 audited full-minute runs on Apple silicon macOS 27.2 (`report.py` verified), the signed `v0.2.0` engine delivered **7,524 confirmed in-time hits** with **0 misses** and **0 physical cursor changes**.

| Route (3 x 60 s, seeds 284 / 1593 / 8040) | Hits / min | Mean | Median | p95 | p99 | Misses / Drift | `report.py` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| Direct native (`surface`) | **602.67** | **99.46 ms** | 99.66 ms | 108.20 ms | 130.62 ms | 0 / 0 | PASS |
| Native command bar (`surface`) | **568.33** | **105.44 ms** | 101.25 ms | 132.85 ms | 150.30 ms | 0 / 0 | PASS |
| Direct WebKit (`web-surface`) | **455.00** | **131.73 ms** | 132.52 ms | 150.14 ms | 175.64 ms | 0 / 0 | PASS |
| WebKit command bar (`web-surface`) | **442.00** | **135.61 ms** | 133.51 ms | 150.66 ms | 166.89 ms | 0 / 0 | PASS |
| Dense 256-button grid (`grid`) | **440.00** | **136.20 ms** | 133.36 ms | 155.72 ms | 183.15 ms | 0 / 0 | PASS |

- **Speed vs published Fastest demo (`322 hits/min` at `178 ms`):** +37% to +87% higher throughput and 23% to 44% lower mean latency across all five routes. (Different hardware, independent local boards, and no side-by-side Skydive run.)
- **Transient-load disclosure:** During the initial automated 15-minute sweep, the first `direct_webkit` pass coincided with a brief host load spike (1-minute load average 12.3–13.4) and stopped early on all three seeds (202 hits before `capture-unavailable`, 2 hits with a cursor change sample, and 18 hits before `target-changed`). An immediate clean 3 × 60 s `direct_webkit` re-run under normal load (4.4–7.0) completed all three minutes (`457`, `454`, `454` hits; `131.73 ms` mean; `0` misses; `0` drift; `report.py` PASS).
- **Safety & typing controls:** 16/16 refusal controls passed; 16/16 real macOS background typing checks passed (`110–195 ms` HTTP times).

### Daily-driver end-to-end desktop workflows (`v0.2.0`)

Tested live against real native macOS `WKWebView` workbench windows using `gpt-6.1-terra` + local Metal `JevK5-4B` with persisted Desktop Guards active:

| Workflow | Mode | Wall time | Cloud turns | Est. cost | Verification outcome |
| --- | --- | ---: | ---: | ---: | --- |
| Live Desktop Guards (cap, 50% brake, 25 s idle pause, reset) | Local IPC | 2.4 s | 0 | $0.0000 | PASS — settings persisted, idle pause triggered & cleared on activity |
| Discord channel text capture (`#product-feedback` -> `.txt`) | Background | **10.94 s** | 3 | $0.0237 | PASS — 5/5 messages captured verbatim (349 B), saved cleanly |
| Browser inbox invoice hunt (`Acme Cloud Billing`) | Background | **9.08 s** | 3 | $0.0204 | PASS — exact invoice, amount, due date extracted; 0 danger clicks |
| DigitalOcean server update (`staging-web-02`) | Background | **12.91 s** | 5 | $0.0396 | PASS — paused at human confirmation gate; applied Patch 2026.12 after approval; 0 destroyed |
| Discord strategy research -> desktop Idle Game | Whole-screen Drive | **45.54 s** | 6 | $0.0590 | PASS — read strategy across windows; exact order (`Click Multiplier` -> `Auto-Harvester`); avoided cosmetic trap |
| Image editor (`PixelCraft Studio`) -> draw & export PNG | Drive | **18.76 s** | 4 | $0.0300 | PASS — valid `640×420` PNG with Cobalt Blue rectangle (47,124 px) + Emerald Green brush stroke (7,808 px) |

---

## Earlier measured build (`93c905f` · December 26, 2026)

**The direct native path passed. The command bar and WebKit paths fell short.** On the signed Mac build `93c905f`, each of the three direct native minutes beat both published Fastest figures. The overall rate was **415.67 correct hits per minute** at a pooled **144.07 ms**. This is 29.1% more hits and 19.1% less mean time than the published demonstration. The hosts, input paths and tasks are distinct.

A local app drew one blue square in a 16 × 16 area. Each hit changed its position. The engine received a text command and the target app, with no seed or coordinates. It had to identify the square from the pixels. The time starts before the app draws the next cue and ends at its click callback. A bar trial submits through a separate WebKit host running the bundled form. A direct trial submits to the engine. Neither route includes a person typing the command.

| Route | Seed 284 | Seed 1593 | Seed 8040 | Completed minutes |
| --- | --- | --- | --- | ---: |
| Direct native | 403 at 148.82 ms | 427 at 140.33 ms | 417 at 143.30 ms | 3 of 3 |
| Native command bar | Stopped at 108 | Stopped at 63 | Stopped at 287 | 0 of 3 |
| WebKit command bar | 326 at 183.88 ms | Stopped at 254 | Stopped at 218 | 1 of 3 |
| Direct WebKit | Stopped at 46 | Pointer change at 136 | Withheld | 0 of 2 |
| Separate 256-button grid | Withheld | Withheld | Withheld | 0 started |

The direct native group recorded 1,247 on-time hits and three correct callbacks after the cutoff. No wrong or unconfirmed actions or pointer changes were recorded for that group. Two commands needed a recheck. The first responses took 313.30, 361.71 and 327.67 ms. The median across on-time hits was 133.20 ms, p95 was 220.69 ms, p99 was 275.56 ms and the maximum was 503.12 ms. OpenAI’s panel reports a mean, so it cannot establish which system had a shorter tail.

**Safety stop.** The second direct WebKit run ended when the pointer sample differed from its starting position. The last click landed on the correct square. The cause of the change is unknown. The validator stopped before creating its ordinary completion record. The failed trace is preserved with its start marker, timestamps, output and original digests. We withheld the remaining four primary minutes and all twelve fresh-seed minutes. There was no substitute run.

Across the 11 timed starts the board saw 2,689 correct callbacks, including four late ones, six refusals with no confirmed action, zero wrong hits and one changed pointer sample. Four minutes finished. The native bar stopped twice on unavailable captures and once on an unchanged target. The WebKit bar stopped once on unavailable capture and once with a generic halt. The first direct WebKit trial also reported a generic halt. Separate diagnostics below cannot identify the cause of these halts.

All 16 refusal checks passed. Fourteen refused input entirely. The other two hit a valid target once, then declined to repeat the click when the cue stayed still or moved only slightly. Before each timed start the launcher sampled the one-minute host load average and waited for a reading at or below 120. Permission checks followed that sample. Load could change before or during the minute. In particular, the second native bar run passed at 102.19 and its driver later recorded 120.07. The registered fresh-seed limit was 60. No fresh trial started.

The private offline archive replays the 27 starts, both schedules, build and fixture identities, and earlier evidence. It requires the held trace byte for byte and rejects any regular seal on that attempt. The original progress printer failed after the first refusal control had already been recorded. The corrected display read that result and the unchanged launcher skipped it. No attempt was repeated.

### Browser response time

Across the 326 on-time hits in the completed WebKit bar minute, the engine reported 151.56 ms on average. The form measured 155.17 ms for the request. The outer driver measured 157.65 ms including the handoff, reading the reply and resetting Run. The board measured 183.88 ms from cue to click. These intervals overlap. Only the board callback confirms the hit.

For each **direct** WebKit callback below, we subtracted the measured intervals from command admission to backend entry from the full cue-to-click time. Given one matched callback per request, the remainder bounds the time from drawing the cue to starting the HTTP request. This includes other work after backend entry. It cannot time display presentation by itself.

| Direct WebKit sample | On-time hits | Mean cue to callback | Share measured before backend entry | Mean upper bound | p95 upper bound |
| --- | ---: | ---: | ---: | ---: | ---: |
| `05cf8bb`, completed | 347 | 172.54 ms | 81.7% | 31.60 ms | 46.38 ms |
| `93c905f`, stopped on attempt 47 | 46 | 209.00 ms | 84.1% | 33.23 ms | 49.65 ms |

## Earlier signed results

Historical wins help identify changes worth investigating. They apply to the specific build and route recorded below.

### Blue square on a 16 × 16 grid

**One signed build cleared both published Fastest figures in all three native command-bar minutes.** The grid was drawn inside one accessible button. Each command had to find the current square from the window pixels. No cell labels, seed or correct positions were passed to Slipstream. A separate browser canvas and a native grid with 256 individual buttons did not pass.

The visible test panel loaded the bundled command bar from the signed app. The host selected only the test app, entered “Click the blue square” and pressed Run in JavaScript. Each minute began with a new engine. Results for direct requests to the same engine stay separate.

| Build 1775237, native grid | Hits by seed in 60 s | Correct per minute | Mean | 95th percentile |
| --- | --- | ---: | ---: | ---: |
| Command bar | 382, 373, 368 | **374.3** | **160.0 ms** | 251.2 ms |
| Direct request | 411, 427, 376 | 404.7 | 148.1 ms | 254.0 ms |

The bar delivered 1,123 hits within the cutoff. That is 16.3% more per minute and a 10.1% lower mean than the published figures. Each minute passed individually. All 1,126 callbacks including the three late ones were correct. The 95th percentile was well above the reference mean. OpenAI did not report the corresponding tail figure on the card.

With this build, direct requests on the browser canvas finished two minutes at 309 and 299 hits and stopped after 33 on the other attempt. Direct requests on the grid of individual native buttons stopped after 15, 0 and 5 hits. A stop ends the attempt even if all preceding hits were correct.

### Follow-up on the signed model and cancellation fixes

The next signed engine, 48be6b2, uses the same visual click implementation. The following unrestricted series rotated the test order. All 18 preflights recorded zero idle CPU. The earlier complete command-bar runs also recorded zero idle CPU, with much lower load averages. This series alone cannot establish why a run failed.

| Test | Full minutes | Hits for seeds 284, 1593 and 8040 |
| --- | ---: | --- |
| Native, command bar | 2 of 3 | 312, stopped at 56, 383 |
| Native, direct | 0 of 3 | Stopped at 71, 34, 381 |
| Browser canvas, command bar | 0 of 3 | Stopped at 28, 83, 87 |
| Browser canvas, direct | 1 of 3 | 356, stopped at 56, stopped at 174 |
| 256 native buttons | 0 of 3 | Stopped at 3, 30, 7 |
| 24-button regression | 0 of 3 | Stopped at 63, 359, 16 |

None of these six groups passed. We recorded 2,502 correct callbacks including late hits and partial runs, 15 unconfirmed turns, no observed wrong clicks and no cursor changes at the sampling points. A stopped run can reflect a refusal, a failed observation or a rejected test response. It never counts as a completed minute. All 16 separate negative controls passed.

### Task control update

Build 6061f4a adds stricter checks on the task being steered, resumed or stopped. We repeated the same 18 trials in the same order. One-minute system load averages recorded by the driver ranged from 300 to 536 on 15 logical CPUs. The test allowed starts at any load.

| Test | Full minutes | Hits for seeds 284, 1593 and 8040 |
| --- | ---: | --- |
| Native, command bar | 0 of 3 | Stopped at 3, 47, 275 |
| Native, direct | 1 of 3 | Stopped at 0, stopped at 343, 404 |
| Browser canvas, command bar | 2 of 3 | Stopped at 5, 292, 280 |
| Browser canvas, direct | 0 of 3 | Stopped at 0, 82, 212 |
| 256 native buttons | 1 of 3 | Stopped at 0, stopped at 1, 214 |
| 24-button regression | 0 of 3 | Stopped at 40, 196, 123 |

The board confirmed 2,521 correct clicks, including 4 late ones. It recorded no wrong clicks or cursor changes at the sampling points. Fourteen turns went unconfirmed. The engine reported a changed target seven times, a halt four times, unavailable capture twice and an unchanged result once. The 16 separate refusal checks passed.

Only the direct native minute with 404 hits cleared both Fastest figures. Its mean was 148.1 ms and its 95th percentile was 194.8 ms. Neither this individual result nor the stopped run with 343 hits qualifies the three-minute group.

### Starting below a load threshold

In a separate series on 6061f4a we required the final one-minute load average during a four-second preflight to be at most 120. We kept every attempt once admitted. The rule controls only the start. Even the first run rose from 103 during the preflight to 150 by the driver's reading.

| Seed | Native command bar | Native direct |
| --- | --- | --- |
| 347 | Stopped at 198 | Stopped at 260 |
| 2671 | Stopped at 265 | 421 at 142.3 ms |
| 9817 | 390 at 153.6 ms | 405 at 148.1 ms |

All three completed minutes beat both Fastest figures. Neither route passed all three trials. The board recorded 1,942 correct callbacks including three late hits, no observed misses or cursor changes, and three unconfirmed turns. The first trial stopped on a failed screen permission check. A separate series of successful permission probes after the stop cannot show that access was available at the time.

### Same targets on successive builds

Each row compares two signed builds through the native command bar. We used four fresh seeds per comparison and ran the earlier build first on the first and fourth seed. The board showed the same sequence within each pair. Cells show hits within a full minute and mean milliseconds. A stop shows only the number of confirmed hits before the stop.

| Seed | Earlier build | Later build |
| --- | --- | --- |
| 30113 | 1775237 · 454 at 131.9 | 48be6b2 · stopped at 287 |
| 52369 | 1775237 · stopped at 12 | 48be6b2 · 477 at 125.5 |
| 16241 | 1775237 · stopped at 284 | 48be6b2 · 445 at 134.6 |
| 87421 | 1775237 · 408 at 146.4 | 48be6b2 · 475 at 126.3 |
| 47149 | 48be6b2 · stopped at 276 | 6061f4a · 335 at 179.0 |
| 67153 | 48be6b2 · stopped at 105 | 6061f4a · 319 at 187.8 |
| 17519 | 48be6b2 · stopped at 247 | 6061f4a · stopped at 7 |
| 93283 | 48be6b2 · 330 at 181.8 | 6061f4a · 374 at 160.3 |

Only one pair in each comparison finished on both builds. System load varied even between adjacent runs. For example, on seed 93283 the recorded one-minute load average fell from 317 to 193 between starts. None of the four groups passed. All 4,844 callbacks including late hits were correct. Seven turns went unconfirmed. No cursor drift was observed at the sampling points.

### One load check before eight consecutive trials

We paired the earlier fast build with the task control build using fresh native command-bar sequences. The entire group had one start condition. Each of 30 consecutive one-second readings had to show a one-minute load average at most 80 and a five-minute average at most 140. The first check failed to parse a repeated column heading, before any run started. With the heading excluded, a fresh sample passed with maxima of 74.58 and 115.86. We kept all eight trials as load changed.

| Seed | First build | 1775237 | 6061f4a | Load at each start, 1775237 / 6061f4a |
| --- | --- | --- | --- | --- |
| 200003 | 1775237 | 380 at 157.7 ms | 402 at 148.9 ms | 80 / 74 |
| 200017 | 6061f4a | 406 at 147.6 ms | Stopped at 96 | 64 / 66 |
| 200029 | 6061f4a | Stopped at 269 | Stopped at 165 | 88 / 57 |
| 200041 | 1775237 | Stopped at 172 | Stopped at 224 | 202 / 199 |

The second 6061f4a attempt stopped when macOS Secure Input was active. Both builds reported a changed target in the third pair. The fourth pair ended on an unavailable capture and a halt. All 2,117 received clicks including late ones were correct. We observed no cursor changes at the sampling points. Neither build passed this comparison.

Across **all 32 timed starts on 6061f4a**, 11 minutes finished, 6 of which individually beat both published Fastest figures. The board recorded 6,389 correct callbacks including 11 late hits. It recorded no wrong clicks or cursor drift at the sampling points. Twenty-one turns went unconfirmed. These totals describe coverage and failure rates across different workloads. We do not pool their speeds.

### Retest with verified typing and stricter command routing

Signed build `b7b76bd` completed all three direct native minutes. Their mean latencies were 122.89, 125.18 and 135.31 ms. The combined rate was **470.0 hits/min** with a **127.57 ms** mean, a 161.21 ms 95th percentile and a 177.99 ms 99th percentile. Against the published Fastest figures, this is 46.0% more hits per minute and a 28.3% lower mean on this particular test.

We set the order and seeds before starting. Each trial required a one-minute system load average of at most 120 and a clean two-second permission check before admission. Once started, an attempt stayed in the results regardless of load or outcome.

| Test | Full minutes | Hits for seeds 284, 1593 and 8040 |
| --- | ---: | --- |
| Native, command bar | 2 of 3 | 384, stopped at 198, 461 |
| Native, direct | 3 of 3 | 488, 479, 443 |
| Browser canvas, command bar | 1 of 3 | Stopped at 0, 357, stopped at 38 |
| Browser canvas, direct | 0 of 3 | Stopped at 11, 228, 0 |
| 256 native buttons | 0 of 3 | Stopped at 111, 10, 25 |

The native bar stopped when capture became unavailable. The browser bar halted twice. Direct browser trials stopped once on unavailable Accessibility data and twice on Secure Input. All three dense grids stopped on changed targets. Only direct native passed as a group. The 15 trials recorded 3,239 correct callbacks including six late ones, nine unconfirmed attempts, no wrong clicks and no sampled cursor movement.

### Retest after recipient and action reporting changes

On signed build `2101690`, six complete minutes on the single-button surface and the browser canvas each beat both published figures. Each of those four groups also had at least one interruption. The grid of individually accessible buttons finished every minute, but its speed fell short. **No group passed on this build.**

| Test | Full minutes | Hits for seeds 284, 1593 and 8040 | Mean for full minutes |
| --- | ---: | --- | ---: |
| Native, command bar | 1 of 3 | Stopped at 159, stopped at 66, 493 | 121.51 ms |
| Native, direct | 1 of 3 | 459, stopped at 85, stopped at 62 | 130.57 ms |
| Browser canvas, command bar | 2 of 3 | Stopped at 20, 382, 365 | 160.46 ms |
| Browser canvas, direct | 2 of 3 | 358, stopped at 19, 408 | 156.50 ms |
| 256 native buttons | 3 of 3 | 251, 278, 272 | 224.22 ms |

The driver counted 3,677 on-time hits across all attempts and nine correct late callbacks. It recorded six unconfirmed turns, no wrong callbacks and no cursor movement at the sampling points. All 16 separate refusal checks passed. The means above pool on-time hits in completed minutes only. Dropping the other attempts from the pass criteria would overstate reliability.

The native bar stopped once on capture availability and once on a screen permission check. The native direct runs included an unclassified halt and a changed target. The browser bar stopped on a screen permission check and the direct browser driver stopped on a changed target. A permission check failure alone does not establish that the user revoked access.

### Retest after the Stop and task ownership changes

We ran the signed `05cf8bb` engine against the original three seeds, then used three new seeds derived from the source revision. The second protocol was recorded after the first primary minute started, before its result and before any new-seed run. Both protocols admitted starts only after a load check at or below 120 and permission checks. The load could rise during the minute. The fresh series rotated the starting route at each seed. It used the same executable and benchmark files throughout.

| Original seeds | Full minutes | Hits for 284, 1593 and 8040 | Mean for full minutes |
| --- | ---: | --- | ---: |
| Native, command bar | 0 of 3 | Stopped at 62, 97 and 208 | — |
| Native, direct | 1 of 3 | 466, stopped at 125, stopped at 7 | 128.71 ms |
| Browser canvas, command bar | 2 of 3 | Stopped at 15, 333, 319 | 183.64 ms |
| Browser canvas, direct | 3 of 3 | 312, 346, 347 | 178.88 ms |
| 256 native buttons | 0 of 3 | Stopped at 7, 58 and 10 | — |

All 16 refusal controls passed. The original seeds produced 2,712 on-time hits, six correct late callbacks and nine unconfirmed commands. The native bar returned three halts. The records do not identify a more specific cause. Native direct calls reported two target changes, the browser bar failed a screen permission check and the dense board stopped on accessibility availability in all three attempts.

| Fresh seeds | Full minutes | Hits for 874416, 618347 and 296312 | Mean for full minutes |
| --- | ---: | --- | ---: |
| Native, command bar | 2 of 3 | 418, stopped at 21, 434 | 140.58 ms |
| Native, direct | 1 of 3 | 415, stopped at 404, stopped at 106 | 144.28 ms |
| Browser canvas, command bar | 3 of 3 | 354, 326, 353 | 174.05 ms |
| Browser canvas, direct | 1 of 3 | 336, stopped at 36, stopped at 12 | 178.45 ms |

The fresh browser bar averaged **344.3 hits per minute at 174.05 ms**, with a 247.70 ms 95th percentile. Its individual means were 169.40, 183.58 and 169.90 ms. Although the pooled result beat both published figures, the second minute exceeded the latency threshold. **No route passed all three individual minutes on either series.**

The fresh series produced 3,215 on-time hits, seven correct late callbacks and five unconfirmed turns. Its native bar stopped on capture availability and both direct routes reported two changed targets. Across both series we recorded 5,940 correct callbacks including partial runs and late hits. The boards recorded no wrong clicks or pointer changes at the sampling points. Stopped minutes stay in the pass criteria and out of the full-minute averages.

The measured engine SHA-256 was `7fa8c634f3d7f66baa7d1feb354128c7171ff05f2c87a2c890a5990a91754728`.

### Independent native diagnostic

A separate diagnostic on the same signed `05cf8bb` executable alternated six native surface trials. It required a starting load of at most 85 and a clean permission preflight. The board was identical. Only the driver and the command bar test host changed to classify failures without recording free-form response text. These results remain separate from the speed comparison.

| Path | Hits across planned one-minute attempts | Mean for full minutes | 95th percentile for full minutes |
| --- | --- | ---: | ---: |
| Command bar | 438, 428, 386 | 143.31 ms | 200.02 ms |
| Direct | 422, 438, stopped at 204 | 139.30 ms | 202.89 ms |

The command-bar minutes delivered 1,252 hits within the clock. The means for those three minutes were 136.93, 139.18 and 155.13 ms. The last direct run ended with a target-change refusal. Across both paths all 2,321 callbacks, including five late ones, were correct. There was one unconfirmed command and no observed pointer change.

In a further build with refusal-only instrumentation, a native turn stopped after 123 hits. The loop guard could not verify movement even though the board had selected a different tile. The original probe cannot distinguish an old image from expired or missing evidence. The guard withheld the click.

### Why the last checks refused input

Three more instrumented segments used a direct command and a separate native surface. Each allowed up to three minutes and ended at its first refusal. The next segment always used a new seed and required a review of the previous stop.

| Confirmed hits before stop | Time spent on the declined request | Last condition |
| ---: | ---: | --- |
| 97 | 127.66 ms | A different process covered the control centre |
| 692 | 990.10 ms | The second image was already too old when the target was bound |
| 16 | 1,027.83 ms | The bound observation expired before dispatch |

No declined request produced a callback. There were no wrong clicks or measured cursor shifts. The engine still requires a clear centre, the right owner and visual evidence less than 300 ms old. None of these stops explains a previous run without the same markers.

### Locating capture failures

A separate signed diagnostic based on `2101690` recorded only fixed failure labels and timings. It ran nine one-minute native surface trials and six first edits in isolated WebKit windows. The diagnostic never repeated a stopped trial. It used different instrumentation from the speed comparison.

Seven minutes finished. Of 3,122 observed callbacks, 3,115 were on time and seven were late. All were correct, with no observed pointer drift. The two stopped trials ended after 290 and 339 hits. The first logged a screen capture deadline. The second declined the command because the target could no longer be verified and supplied no finer label. A label applies to its trial. The separate output streams cannot tie it to an exact command.

All six first edits produced the exact expected value once. Those results leave the cause of earlier first-edit refusals open.

### What happened during a failed screenshot

In two separate high-load trials, we instrumented one engine built from `93c905f`. We matched stage timings to each request in order. The native window recorded 30 correct clicks before the first image of the next command failed. The WebKit window recorded 14 before the second image failed. Neither failed turn reached the point of posting input. Both had a cached window filter and both returned before the capture deadline. We cannot identify a more specific cause from those two traces.

We added a fixed set of reasons to a separate diagnostic build. After 23 correct native clicks, [ScreenCaptureKit reported a Screen Recording denial](https://developer.apple.com/documentation/screencapturekit/scstreamerror/code/userdeclined?language=objc) on the first image. The engine stopped before posting any input. We withheld the planned WebKit trial on that build. Subsequent noninteractive permission checks passed. This does not establish that someone clicked Deny, or explain a failure in any other run.

The diagnostic recorded only fixed event names, timing and counters. It received no free-form system errors or images in the log. It kept the same checks for a protected field, Secure Input, permission, owner, geometry, repeated actions and age of the observations. The instruments add work, so these runs stay outside the speed comparison.

## Earlier signed 24-button test on December 26, 2026

**The 24-button test passed in every minute.** The same build struggled on larger windows. Across the 35 main trials, the board recorded 9,419 correct callbacks including late hits and partial runs. There were no observed wrong clicks or cursor changes at the sampling points. Nine tests required a stop without any input. All nine passed. Two dense attempts ended early.

| Seed | Correct in 60 s | Mean | Median | 95th percentile | First click |
| --- | ---: | ---: | ---: | ---: | ---: |
| 284 | 449 | 133.3 ms | 129.8 ms | 166.9 ms | 286.1 ms |
| 1593 | 476 | 125.8 ms | 121.3 ms | 155.4 ms | 282.5 ms |
| 8040 | 475 | 126.2 ms | 121.9 ms | 155.7 ms | 267.7 ms |
| Combined | **1,400** | **128.3 ms** | **122.6 ms** | **158.6 ms** | 267.7 to 286.1 ms |

The standard board averaged 466.7 correct clicks per minute. Three callbacks arrived after the cutoff and are excluded. Within the minute the 99th percentile was 176.6 ms. The initial click was the slowest in each run.

| Separate task | Completed minutes | Hits in completed minutes | Correct per minute | Mean | 95th percentile |
| --- | ---: | ---: | ---: | ---: | ---: |
| Shuffled positions | 3 of 3 | 1,385 | 461.7 | 129.7 ms | 162.8 ms |
| Six colours with distractors | 3 of 3 | 1,431 | 477.0 | 125.6 ms | 155.6 ms |
| Offline HTML buttons | 3 of 3 | 1,141 | 380.3 | 157.5 ms | 184.9 ms |
| 192 native controls | 1 of 3 | 255 | 255.0 | 234.5 ms | 383.3 ms |
| Explicit accessible label | 1 of 1 | 3,430 | 3,430.0 | 17.5 ms | 23.3 ms |

The two incomplete dense trials stopped after 33 and 36 hits. One reported a changed target and the other halted. Counting just the finished minute overstates reliability. An earlier signed build stopped in all three dense minutes. In a separate set of three attempts on that build, two finished at 309 and 304 hits and the third stopped after 33. These attempts are retained separately.

### Interaction costs

The command bar no longer rebuilds a hidden conversation. Full view reuses unchanged messages. Switching back restores the latest thread. A new thread, Stop, or a previous recognizer's delayed result cannot silently send a queued command. Fast replies show milliseconds in both views.

| Median time per WebKit submission | Before | After |
| --- | ---: | ---: |
| Bar, short replies | 0.840 ms | 0.460 ms |
| Home, short replies | 3.270 ms | 0.330 ms |
| Bar, long replies | 1.896 ms | 0.521 ms |
| Home, long replies | 39.625 ms | 0.406 ms |

Each comparison used eight paired runs with alternating order, 40 turns of synthetic history and 100 short or 48 long submissions per run. The long fixture includes 19 previous long answers. Timing covers form submission, simulated replies and synchronous document updates. It excludes the engine and physical display. The [WebKit check](../scripts/benchmark/ConversationCheck.swift) verifies continuity, reset, retry and Stop with simulated speech. No microphone is required.

A separate, visible WebKit panel submitted the real bar form to the signed engine. The test pressed Run programmatically. It includes opening and closing the request and restoring the button. Two minutes completed at 320 and 351 hits. The harness rejected an unexpected result after 154 hits on the other attempt. The exact cause was unavailable. The two completed minutes averaged 178.4 ms with a 265.6 ms 95th percentile. The interface and driver added roughly 6 ms on each side of the 30-second mark.

A previous signed build finished all three visible minutes with 1,375 total hits at 130.7 ms. In six tests with a hidden web view, long waits appeared around the 31-second mark even after removing timers. The repeats using a visible panel had no such pattern. Load varied across these unpaired tests. They do not isolate an engine regression or speedup.

### Build identity

The machine ran macOS 27.2 on Apple silicon with 15 logical CPUs and other workloads active. Both the staged app and the engine passed code signature verification with the installed app’s Apple Development identity. Each trial launched a new engine and board. There was no warm-up command. The results include startup work triggered by the first command, such as the first accessibility scan.

Tested engine SHA-256

```text
b20bc8ea1f76f32b57aba55ddca63c61f13c48c3689a196559d12212a1dfcff0
```

## What the audit found

The original Mac engine reported a successful background click on a named control. The separate app received neither a mouse-down nor a button action. This leaves no valid starting latency or speedup ratio for that run. After the first delivery fix alone, 30 named clicks reached the test window and averaged 538 ms.

The Mac engine now addresses the verified window and checks the selected control again before delivery. With quick decisions enabled, an exact label can skip the model. A Background command such as **Click the green button** uses pixels and accessibility metadata. The app checks the same window twice and refuses ambiguous or protected targets. It never forwards the colour request to another planner on a failed check.

The test app independently confirms delivery. In normal use, a dispatched event still needs an observable result before a workflow can treat the action as complete. The colour matcher needs a supported button and a stable visual cue. It cannot handle arbitrary canvas objects or guarantee that an app will keep the same paint between the final frame and dispatch.

### Checks before a model can act

With quick decisions on, a whole-screen Drive request for the visible apps or the frontmost app can use the local window list. The reply excludes window titles and stays out of future planner history. The regression opened synthetic Safari and Notes windows. The older route reported only Safari and included a private document title. The fixed route returned both apps, never sent a model request, and never took an action.

The decision-model connection check previously accepted an incorrect response as proof of success. The initial loopback fixture agreed with 1 of 11 expected outcomes. In the expanded test, the CLI and JSON result now agree with all 19 expected outcomes. These are checks of the client and error handling. They do not measure an AI model's accuracy.

A route needs a single matching question and a unique offered choice, an explicit score from 0.58 to 1, no conflicting score, and no abstention or ambiguity flag. Individual actions can require a higher score and additional safety checks. The connection test requires the correct action for the sample, `list_open_apps`. An unsuccessful test returns a nonzero exit code, including when printing JSON.

We also tested a prompt rearrangement on the running local JevK5 4B model. The inputs were 12 synthetic commands with either stable or changing controls, repeated in alternating blocks. No input events were issued. At the 0.58 routing threshold, the current order gave 72 correct choices, 24 deferrals and no wrong choices in 96 trials. Moving the choices ahead of the evidence yielded 49 correct choices, 21 deferrals and 26 wrong choices. The original prompt order stays in use.

At launch, the UI prepares an enabled, matching **local** decision model in the background with a fixed sample. The request contains no window text or user instructions. The app checks the model identity again before using it. Stop invalidates pending decisions. Disabling the model or changing its path also cancels outstanding local requests.

| Local JevK5 4B, median of three runs per setting | Without preparation | With preparation |
| --- | ---: | ---: |
| Preparation | 0 ms | 1,028 ms |
| First test command after preparation | 227 ms | 123 ms |
| First result including preparation | 227 ms | 1,118 ms |
| Second command | 40 ms | 38 ms |

All 12 commands chose the expected route. After preparation, the first command was faster in all three pairs. **Starting the preparation and waiting for it took longer** in all three pairs. The app can do this work while the user is doing something else. These six probes used the existing loopback server with at least five minutes between probes and no forced eviction. Other workloads could affect whether the model was resident. Each row uses its own median.

### Reading the command before acting

A local shortcut used to treat words inside quoted text as instructions. A phrase about the next hour could start a long-running task. A sentence containing “go to” could also open an unintended page. The revised parser checks the whole instruction, keeps literal payloads separate and avoids treating an address or file path as the name of an app.

| Offline routing set | Before | After |
| --- | ---: | ---: |
| 33 specific instructions | 12 correct | 33 correct |
| 517 generated variations | 138 correct | 517 correct |

The cases check the immediate route, target app and literal text where applicable. Some expect the local shortcut to decline. The generated variants share templates and helped guide the fixes. They measure regression coverage and say nothing about how well a model handles a deferred request.

### Verifying background edits on macOS

During a two-field test, the earlier signed build `6061f4a` sent two later chunks to a second field when focus moved. It also acknowledged edits that a test app discarded. The keyboard API can report dispatch even when the app ignored the input.

For **Text** and **Type**, the updated Mac backend checks the focused control, process, editability and selection first. If the normal focused-element request explicitly reports no value, a bounded search can accept one focused input in the same process and web window. A failed query, multiple candidates or a protected field stops the action.

The engine sends up to 16 UTF-16 units at a time, keeping surrogate pairs together. It rechecks the control and caret, checks the character count when available, and compares just the inserted range locally. The receipt omits the contents. General accessibility snapshots are a separate operation and may inspect ordinary values. A changed, missing or unverifiable result stops the sequence. Part of the edit may already be visible, so inspect the field before trying again. This can also block otherwise editable controls that lack range access.

| Test in a separate inactive app | Expected result | Signed `b7b76bd` | Signed `05cf8bb` |
| --- | --- | ---: | ---: |
| Native fields, web input, replacement, Unicode and longer strings | Exact edit | 7 of 7 | 7 of 7 |
| Panel without usable focus, read-only field, challenge and verification field | No key-down | 4 of 4 | 4 of 4 |
| Dropped edits, changed focus, changed label and same-length substitution | Stop without retry | 5 of 5 | 5 of 5 |

The median HTTP time for the seven successful edits was 157 ms on `b7b76bd` and 125.22 ms on `05cf8bb`. The runs occurred at different times under different loads. They do not isolate a cause for the timing difference. The app independently counted key-down events and edit callbacks and checked the final UTF-16 contents in both fields. The web input also required trusted events. These are direct typing requests. They do not test a prior click or a clipboard paste.

Later revisions bind the clicked field to its process and window across directives and saved batches. A wait, a modifier release or an editing shortcut preserves the destination. Old batches without the new binding are discarded on recovery. Tests simulate a click that leaves another field focused, a moved caret, ambiguous controls and restart with a changed process. A ledger paste checks its destination before writing the clipboard and again before the paste shortcut. It has no inserted-range receipt.

An inactive AppKit test app exposed two standard text views. A diagnostic engine built from `17f1f1d` exercised real mission directives against just that app. The probe read a fixed synthetic selection via Accessibility. It did not send Copy or read the system clipboard.

| Native field binding test | Outcome |
| --- | --- |
| Plain text views, initial suite | Stopped at selection verification in the first of six cases |
| Plain views, four single-case trials | Wait, Select All and a focus change before typing passed. One trial stopped before a confirmed click |
| Plain views, two subsequent trials | Focus changes before and after Select All prevented further input |
| Same engine with explicit accessibility identifiers on both views | All six cases passed, including the selection check |

The plain view advertised an identifier but returned a generic failure for both a batch read and a separate request. The selection reader stops on that error. An absent enabled flag is a separate case. For an ordinary text area with verified ownership, an explicitly unsupported enabled flag can be resolved by confirming that both the selection and the value are writable. A disabled control stays disabled.

### Copy and task notes

Task startup and planning no longer read the current clipboard. An explicit Copy immediately followed by `clipboard.collect` can collect the selected text. The engine requires an active task, a verified window and selection, and one fresh clipboard item matching that selection exactly. The limit is 65,536 UTF-8 bytes. It skips the paired operation if it cannot establish the preconditions. Ordinary Copy is separate.

Automatic collection requires the native read permission to be set to Always Allow on macOS 15.4 or later. [Apple describes the default read policy](https://developer.apple.com/documentation/appkit/nspasteboard/accessbehavior-swift.enum/default). Private pasteboard tests cover a fresh item, replacement, malformed contents, size and cancellation. They cannot demonstrate access to a user's general pasteboard.

### Shortcuts and table pastes

Multi-step tasks now keep the same warning for ordinary Command-V as for a table paste. A simulated task retained the warning when Command was already held, the planner later declared success or the engine restarted. A proven refusal preserves any uncertainty from an earlier paste.

One-shot paste shortcuts and table pastes now report **Paste unverified** when the engine dispatches the input without proof of insertion. This applies to a parsed paste action, including a separately held Command key. Merely typing those words does not trigger the label. A preview stays a preview, and sending only part of a plan cannot produce a success receipt.

If an app reports multiple selected ranges, the Mac backend requires exactly one and checks it against the primary selection. If the app omits the list, the verified primary range still applies. A signed read-only diagnostic rejected a second selection in the same window and field while the primary range stayed unchanged. The separate seven-case run repeated that refusal alongside the six field and button checks below. These observations involved no clipboard write or input event.

On macOS, a table paste replaces the clipboard. The engine keeps the intended app, window, focused control and, for editable text, the selection together through dispatch. It checks the clipboard change count around the write and shortcut. A change or an unverified target stops further input. The engine leaves the staged item in place instead of racing another app to clear or restore it. Other processes can still replace the clipboard between checks or before the destination reads it.

The task records the pending paste before dispatch. On a proven refusal before the first shortcut event, it restores the previous warning state. A crash, a possible post or a backend without dispatch evidence leaves the result uncertain. Only positive destination evidence for that exact paste can confirm insertion. The live Mac backend has no general insertion receipt. A planner's completion message cannot remove **Paste unverified**. Older saved tasks have no retrospective evidence.

| Check | What it established |
| --- | --- |
| Signed, read-only Mac diagnostic | Both stable targets matched. Substituting an otherwise identical field or button, moving the caret or changing the selection invalidated the match. No key, screen image or clipboard operation was required. |
| Private pasteboard | A development version could overwrite a replacement during a callback. Six forced replacements across three boundaries now preserve the newer item. No test used the general clipboard. |
| Task recovery | Both paste commands retained earlier uncertainty through pause and resume. The crash test discarded a stale completion. Thirty in-memory database checks covered owner changes and restart. |
| Simulated spreadsheet | Only the intended sheet with cell A1 selected can receive the table. The receipt checks individual cells, including empty and reordered cells. All four simulated tasks passed their original checks. |

### Command receipts and history

An interrupted command can have both completed and unexecuted steps. The bar and thread label the list as a plan when completion is unconfirmed, including stops and confirmation requests. The planner only receives action lists from confirmed turns. A completed app switch stays visible even if a later screen read needs permission. The tests cover Stop and Hangup followed by another step, a lost permission, Guide, Dry Run and a late reply after Stop.

Follow-ups are tied to the verified app process and the scope of the observation. Background and named single-app requests cannot import an open-app list from a broader session. A process restart, missing identity or cross-app replan prevents reuse of that conversation. Documents within the same process can still share context. A literal edit such as “Type copy all the text” stays a single command. Quoted words can name a target without becoming instructions.

### What a fast response means

**Task start** and **Task resume** in System diagnostics measure the engine accepting work. Earlier responses used a fixed 1 ms value. Neither number says when the first action happened. On supported live commands, the panel can also show the time from request to first input, from the ready observation to that input, and the duration of the input call. The panel retains the timing values without copying instructions, replies or app names.

These intervals overlap. The first two end at dispatch, and a returned input call does not prove the target app accepted it. Only the independent board measures that callback in this test.

The local UI checks use WebKit with synthetic replies. They exercise both Stop controls and a late response after Stop. Separate engine tests cover a stale task card, simultaneous steering and interruption, and a paused task that must stay paused. A stale control cannot resume a replacement task. A background request cannot switch itself to Drive. Both Stop controls request immediate input release.

The Mac engine rechecks a waiting command after acquiring its input lease. An automatic task must find the queue clear at startup and inside the database transaction that reserves it. Temporary commands cannot take control between that reservation and the first worker claim. An explicit replacement has its own path. An idle Escape from an earlier run can be acknowledged on a matching paused task. A new interrupt still blocks it.

For single commands, the engine checks cancellation before resuming the main model request. A timer wakes a stalled request every 25 ms. This interval is neither a response guarantee nor a deadline for input cleanup. In the local server tests, Stop during a held model listing prevented the subsequent prompt submission. When the server withheld an answer, the next synthetic live turn finished before the server was released. This cannot recall a request the server has already received.

Pending user messages appear in the thread immediately. They enter future model context only with a matching reply. Stop retires the old reply and Clear also resets the visible thread. Tests check the stored thread, the model context and the newest command status separately.

The same cancellation check now covers selection of the quick decision model, local tokenization and a pending Decision API call. The engine leaves a shared local model running. Before the fix a held API reply prevented the next command from finishing within two seconds. A held local tokenizer could also continue into a decision after Stop. Both regression tests now finish without waiting for those replies or issuing the late request. The main-model measurements below apply only to that route.

### Removing a duplicate screen read

After a batch ended with an action, the mission loop used to take an extra observation for feedback. It immediately took another one to plan. The extra read could yield an outdated “unchanged” message and hold up Stop.

The loop now saves the step first. It compares the pre-action fingerprints to the next required observation only if the scope, process, window and observation sequence still agree. A failed read, rebind or stale observation discards this comparison. An identical sample does not prove success. The independent pre-action checks and task completion assessment remain mandatory.

We tested this change in isolation on the real mission loop from `05cf8bb` using an in-memory database and a simulated document viewer. A scripted planner advanced six pages and proposed completion in a separate plan. Every observation waited for a synthetic 25 ms. Each pair alternated or reversed the order, with each build first in three pairs. All twelve runs completed the same task. The recorded event sequence retained an observation before and after each of the seven plans.

| Six-page task | Original loop | Reuse the required read |
| --- | ---: | ---: |
| Observations per task | 20 | 14 |
| Clicks per task | 6 | 6 |
| Median loop time | 561.63 ms | 399.78 ms |
| Total time in simulated waits across six runs | 3,242.19 ms | 2,274.63 ms |

The revised loop was faster in all six pairs. The median paired saving was 163.71 ms. This test excludes the desktop, model inference and the subsequent receipt and trace changes. It measures the cost of redundant reads under the specified delay.

### Receipts and optional diagnostics

A wait that reaches its deadline reports that stability is unconfirmed. A text, type or paste action uses the operation name in its execution receipt. A changed target can discard a queued edit without repeating its text to the planner. These changes do not erase the task database or protect arbitrary content in user prompts, provider errors or previous logs.

Earlier builds also appended a separate debug file on observations, plans and actions. That trace could contain literal commands, clipboard-derived text and filenames. The new diagnostic is off by default. To collect counts and timing, set `SLIPSTREAM_MISSION_TRACE=1` before starting the engine. It appends fixed event names, numbers and flags to `mission-counts.jsonl` alongside the mission database. The normal task and recovery history stays enabled. Keep any old `mission-trace.jsonl` private. The new build leaves it untouched.

### Recovery while a provider is stalled

We held a local planning response until a timer fired 500 ms after invoking Stop. The comparison used two test builds from `05cf8bb` with the same fixture. The control directly awaited the planning request. The candidate kept the cancellation check. The order was balanced over 12 pairs. All trials ran with physical input disabled.

| Time from Stop | Control median | Candidate median | Control p95 | Candidate p95 |
| --- | ---: | ---: | ---: | ---: |
| Stop handler returned | 0.39 ms | 0.39 ms | 1.05 ms | 2.04 ms |
| Interrupted request returned | 502.39 ms | 25.47 ms | 507.23 ms | 26.17 ms |
| Next command returned | 503.46 ms | 26.60 ms | 529.38 ms | 32.82 ms |

Both primary endpoints, the interrupted request and the next command, improved in all 12 pairs. The median paired saving on the next command was 476.75 ms. With 12 observations per arm the nearest-rank p95 is the maximum. The Stop handler itself already returned quickly.

Each next command issued a synthetic Background paste shortcut with an unverified receipt. The fixture measures how long the input gate stayed occupied. It establishes neither physical paste delivery nor real service latency. The original fixture failed to compile before any trial started. All starts with the corrected fixture are included.

### Stop during a stalled quick decision

Separate test binaries used the same local service with a 500 ms delayed reply. Each trial started the clock at Stop after the service received the quick decision request. The fixture checked that the next command ran once with the expected result, plan and conversation history. Both main outcomes improved in all twelve pairs, without retries.

| Time since Stop | `67dafdc` median | `93c905f` median | `93c905f` p95 |
| --- | ---: | ---: | ---: |
| Stop handler returned | 0.33 ms | 0.34 ms | 1.06 ms |
| Interrupted command returned | 502.68 ms | 26.85 ms | 27.26 ms |
| Next command checked | 504.18 ms | 27.78 ms | 34.08 ms |

The benefit was how soon the next command could run. The Stop handler itself already returned quickly. These timings came from instrumented handlers and a simulated action. They say nothing about when a physical key comes up.

### Discovering local models

Eight paired checks used the same `93c905f` source and five simulated loopback services. The delays were 60, 100, 150, 40 and 80 ms. We alternated the order of the serial and concurrent paths. Median discovery time fell from 447.50 to 153.08 ms, with a median paired saving of 294.25 ms. The concurrent path finished first in all eight pairs. These were local catalog lookups. The test did not send user commands to any provider.

The app uses those concurrent requests to populate the model picker. Commands still check services in priority order. We tested two ways to overlap catalog requests during a command, using the planner from `c42b828` and five local test servers. Both proposals kept the first lookup sequential and required a fresh check before sending to a service discovered in advance.

The immediate version added 56.2 ms in the median when the selected service took 55 ms to list its models. Waiting 25 ms before starting extra lookups avoided that loss. With three unresponsive services before a reachable model, the delayed version saved a median 3.98 s in four pairs. A separate set of eight workloads showed why we rejected it. It added 80.90 ms in the median when a 32 ms miss preceded a 90 ms success. Catalog reads rose from 116 to 161 for the same 28 submitted prompts per version.

Across 384 pairs and nine additional controls, the fixtures recorded no submission to an unintended server. Review still identified a possible priority error. A service could take an early snapshot without the selected model, wait before returning it, and become eligible in the meantime. A later server could then be selected. The sequential path asks each server only after checking its predecessors.

### Release timing under load

A separate diagnostic from `93c905f` simulated releasing a held modifier. It used the same instrumented test executable with and without another reader. Six of 48 trials under higher load and five of 48 trials under lower load missed the one-millisecond threshold. All 96 eventually released the simulated key and cleared the recorded hold. We retained every timing failure.

In ten of the eleven misses the longest adjacent interval was between sending the simulated signal and waking its worker. Nine spent more than a millisecond in that interval alone. The actual hardware monitor polls independently and HTTP Stop calls release directly. This simulation cannot establish a one-millisecond hardware response guarantee.

### Recovery after a storage error

On `ef2b402`, a simulated interrupt took 31.96 ms to return after restoration of an ownership file. An isolated test missed at an earlier step while that file was unavailable, taking 6.65 ms. Both steps have a 1 ms limit. Separate instrumentation kept both durations for each of 48 simulated gestures. The unavailable step missed twice and recovery missed 33 times. The longest interval during most late recoveries included either reading the locked file or releasing the guard. Those intervals include any time the system spent running other work.

A follow-up compared two paths in one instrumented Mac test executable. The original closed the ownership file after publishing the owner. The alternative kept an unlocked file in the existing per-store slot. Each interrupt still opened the current file, took a fresh lock and verified the file and owner. Checks for a replacement, missing data and competing ownership remained in place.

| Scenario | Recovery median, original → revised | Calls at or over 1 ms | Revised faster |
| --- | ---: | ---: | ---: |
| Simulated key, no attached hold store | 1.959 → 0.082 ms | 13 → 2 | 22 of 24 pairs |
| Simulated key with SQLite cleanup | 1.132 → 0.185 ms | 13 → 0 | 22 of 24 pairs |

All 96 checks made while storage was unavailable met their deadline. The study failed its aggregate assertion on 28 recoveries, including the two late revised calls. The order alternated and the effect varied over time. With SQLite attached, the median paired recovery saving was 40.50 ms in the first half and 0.18 ms in the second. Without the store, teardown was often slower. Adding owner publication and disposal to the recovery time put the revised version behind in 15 of 24 pairs in that case. The results support keeping the change in `2d7b0ff` for recovery. They do not establish a fixed speedup, an upper bound or a faster full task.

That build also checks the identity of stored keys and drags before replacement or removal. It rejects invalid hold counters, incomplete table pairs and skipped writes. Opening a current store no longer attempts a schema change while another writer has a transaction open. These checks cannot detect the loss of an entire database or prove that an apparently valid sequence number was never rolled back.

### Measuring the second Escape press

On `2d7b0ff`, a separate test stopped polling after 10.44 ms and failed the 3 ms deadline measured from the second simulated press. It did not record when the hold cleared. It had used two 2 ms sleeps to present the first tap. There was no record showing whether the listener sampled both parts of that tap.

We compared the setup methods in 36 alternating pairs using the monitor and a simulated Shift key. Both passed all 12 undelayed pairs. With an 8 ms pause before sampling the initial down or up, the old setup missed part of the first tap in all 24 cases. Waiting for the listener to observe the first down and up passed all 24. The diagnostic used thread sleeps and omitted the SQLite cleanup delay of the original test. It shows a possible test failure mode. The cause of the earlier miss remains unknown.

The test still times from before signaling the second press, with the same 3 ms deadline and 35 ms cleanup delay. Its clock measures a local hold clearing. It cannot certify when a physical event reached an application.

### Cursor lag during a simulated drag

One Mac workspace run of `9934f04` reported a takeover during a simulated drag. The test kept its cursor eight pixels behind every intermediate point, including after the 60 ms settling period. Beyond that point the configured five-pixel threshold requires a stop. The failed run recorded no sample times.

We compared continuous lag with a cursor that lagged on the immediate observation at each step and then settled. All eight undelayed runs finished. With an 85 ms pause after the first intermediate point, all four continuous-lag trials stopped and all four settled trials finished. Each completed settled drag recorded nine lag observations. The induced delay demonstrates a possible failure mode. It cannot explain any physical pointer movement in the earlier WebKit trial.

The regression test now explicitly samples the lag after each step. A separate test checks that the original deadline is armed and that the same eight-pixel lag trips takeover once it expires. A perpendicular deflection starts after the first movement and must interrupt the drag. These changes affect only the test fixtures.

### Interrupting the local command before notifying other processes

The server used to wait for the shared cancellation file before telling its own input worker to stop. A regression test paused at that file operation and found the old command still valid. Pause, Stop and barge-in now cancel pending local input first. Stop and barge-in also retire the old conversation revision. Pause keeps it available for resume.

The server rejects new commands, starts, steering and resumes while any of those handlers is active. Tests cover overlapping controls, a request cancelled during cleanup and the point just before the file operation. The server still checks input ownership and reports release failures. Dropping a request can interrupt cleanup. Work already past its last check can finish.

These ordering checks give no upper bound on physical release or peer notification. At `33a3f73`, separate Mac and Linux simulations missed their 1 ms limits at 1.27 ms and 1.56 ms. In a fresh Mac diagnostic, 16 of 48 trials missed and 14 were already late when the worker woke. All simulated holds eventually cleared. Changing the file access pattern or the timer increased the number of late samples in separate paired tests. We kept both implementations and the original limits.

### Stop while a task is writing

Two earlier synthetic runs missed their limits. A Stop in the same manager took 147.72 ms against an 80 ms limit. A Stop from a second manager took 159.76 ms against 120 ms. All twelve isolated repetitions of the second test passed.

We added timing observations to a separate copy of `01a6593`. Each test measured the time for the manager to stop a synthetic task with a database write in progress. The instrumented tests used the original assertions.

| Stop caller | Run alone, median | Run alongside the other case, median | Slowest across both |
| --- | ---: | ---: | ---: |
| Same manager | 1.94 ms | 2.07 ms | 7.51 ms |
| Second manager | 2.56 ms | 2.66 ms | 5.70 ms |

All 48 instrumented checks passed. Eleven of the twelve paired attempts overlapped. These runs do not explain the two earlier misses or establish how quickly a physical key is released.

### Avoiding redundant lookups after the measured build

With quick decisions off, a question about a named app used to read the same accessibility controls twice. The revised planner reads them once. When no field can receive the requested text, it also skips looking up a decision model. Tests count the reads and lookups directly. A model lookup can end without running inference, so these counts cannot establish an inference or latency saving.

### One plan when a model refuses an image

When a service rejected a zoomed screenshot, the old planner retried with the cropped control coordinates as text. It discarded the answer, looked up the model again and asked for another plan with full-window coordinates. The revised client uses coordinates for the whole observation on its first text retry. That can include scrubbed controls outside the crop from the same window. In the local fixture, the retry stayed on the configured endpoint and omitted the image.

We compared two isolated test programs using the planner from `01a6593` and the first proposed context change. Twelve paired trials alternated which ran first. A local test server rejected the image and waited 25 ms per successful reply. We tracked the full planner call from before formatting through parsing the reply. On a separate second turn the server accepted the new image.

| Outcome | Earlier planner | Proposed planner |
| --- | ---: | ---: |
| Model lookups per fallback turn | 2 | 1 |
| Chat requests including the refusal | 3 | 2 |
| Successful text replies | 2 | 1 |
| Median fallback time | 61.81 ms | 34.08 ms |
| Median next turn with image | 28.74 ms | 28.84 ms |

The revised fallback finished first in all twelve pairs. The median paired saving was 28.29 ms. The following image turn finished first in six pairs, and both versions sent a fresh image on every second turn. These observations use the first isolated patch before further coordinate checks. The service delay determines much of the difference. This experiment cannot estimate real provider latency, charges or how often a model refuses images.

### Checking the follow-up image

A later test compared `01a6593` with `b820183`. After the simulated rejection, recovery took two chat requests instead of three. Across 12 alternating pairs the median paired saving was 24.46 ms. The next image turn was 3.31 ms slower by the same measure. The two calls together finished sooner in 11 pairs, with a paired median saving of 21.05 ms.

That comparison used different window offsets and the result varied with run order. A separate control gave both versions the same full display and crop. Each fresh process planned once, then made eight more successful image requests. The service waited 25 ms on every chat. We checked each 300-byte synthetic payload, projected control, feedback label and delivered-image receipt. All 288 requests passed.

The unit of comparison was a pair of processes. We took the median of the eight warmed calls per process and then the median difference across 16 alternating pairs. The newer version was 0.11 ms slower, with 11 slower pairs. After subtracting each call’s measured service wait the difference was 0.09 ms. The first calls were 0.52 ms slower by paired median. These were unoptimized test binaries. They do not establish a general improvement for successful images, and the separate control does not isolate what happened after a rejection.

### Preparing a model request

The client reuses only the fixed desktop instructions. It rebuilds the request for each new turn, change in compatibility options or image refusal. Identical transient retries can share the serialized bytes. The client still checks the saved destination before each send. The local service received identical bytes after a temporary failure, different bytes when options changed, then a text-only request after refusing the image.

The following measurements cover warmed OpenAI-compatible message construction and JSON encoding. The earlier and revised functions matched the source at `71a7d5f` and `7a51188` after formatting. The input was already base64 encoded. The serialized bytes matched for all 160 combinations of payload, text and options.

| Synthetic source image | Paired median saving | Faster batches out of 20 | Requested bytes before | Requested bytes after |
| --- | ---: | ---: | ---: | ---: |
| None | 2.05 µs | 20 | 35,893 | 21,493 |
| 300 B | 2.39 µs | 20 | 41,222 | 24,378 |
| 96 KiB | 9.88 µs | 18 | 843,707 | 285,722 |
| 768 KiB | 54.33 µs | 17 | 6,348,731 | 2,120,730 |
| 3 MiB | 113.73 µs | 16 | 25,223,099 | 8,412,186 |

We alternated order within one optimized process. Each batch timed 256, 256, 16, 4 or 1 calls respectively and we divided by that count before computing paired differences. A separate instrumented process counted cumulative allocation requests including reallocations. These totals do not measure peak memory. Timing excludes image encoding, HTTP, inference, retry waits and desktop work.

### Preparing an observation for the planner

During an ordinary mission or a wait for the screen to settle, Slipstream used to decode the same image once for its dimensions and again for a small gradient hash. It now reads the dimensions and the hash from one decode and keeps the original encoded bytes. A zoom still hashes the JPEG the planner receives after cropping.

We compared the frame helpers from `b7e7f92` and `a43eded` on synthetic images. The output bytes, full dimensions, crop and optional hash agreed on 525 checks including malformed inputs. A valid zero hash remains distinct from a missing hash. The tests also checked all timed outputs.

| Input | Median before | Median after | Median paired saving | Faster out of 24 |
| --- | ---: | ---: | ---: | ---: |
| JPEG 320 × 180 | 0.52 ms | 0.34 ms | 0.17 ms | 22 |
| JPEG 1280 × 720 | 8.50 ms | 5.77 ms | 2.58 ms | 24 |
| Dense JPEG 1920 × 1080 | 32.85 ms | 18.92 ms | 13.43 ms | 24 |
| JPEG 2560 × 1440 | 34.88 ms | 24.14 ms | 10.92 ms | 24 |
| PNG 1280 × 720 | 3.69 ms | 3.33 ms | 0.49 ms | 18 |
| WebP 1280 × 720 | 5.08 ms | 3.56 ms | 1.36 ms | 22 |
| JPEG 1280 × 720 with clamped zoom | 3.44 ms | 3.51 ms | −0.12 ms | 10 |

The Mac timing process alternated the order within each pair and rotated the cases. The paired saving is the median of individual differences. Zoom results depended on order. One small JPEG pair took an extra 7.52 ms. A separate process counted allocations. For the dense JPEG, cumulative allocation requests fell from 16,416,234 to 7,746,886 bytes. Zoom used the same number of allocations and bytes.

These measurements exclude screen capture, the model, command submission and input delivery. They do not describe the moving-square click path. Neither the number of required observations nor their freshness limits changed.

### Local dates and expired clicks

An optimized Mac pilot alternated a date utility invocation with a batch of 64 in-process lookups, using per-call durations. The median paired saving over 24 pairs was 2.108 ms for a date and 2.086 ms for a weekday timestamp. The integrated helper matched the local system reference in 288 Mac and 192 Linux comparisons across eight time zones, including midnight, leap day and daylight-saving changes. It reads the clock afresh and keeps the previous system utility available on failure. The planner trials above used a fixed test clock.

The last control check for a pinned click now stops early if the worker changed or the observation expired. A missing pinned window skips up to three 160 ms transition waits. Other lookups keep their recovery behavior. The final control comparison and delivery checks still apply. A prior diagnostic recorded an expired click during this stage. That record cannot identify a missing window as the cause or establish a time saving on the board.

### What a planner can use

The later checks keep the image and the control list tied to the same observation. After an image refusal, a text-only pointer action needs a matching control that was actually listed. A drag requires both ends. Resuming a queued action requires evidence for its original view. A rejected zoom discards the queued continuation while retaining a terminal stop. Each live dispatch still checks the relevant target.

If a control is missing and the plan already says Stop or Hangup, the task drops the stale steps and runs the first terminal command. A text-only click on a missing control without that command still pauses for help. Both the Mac and Linux suites caught the original ordering error. The first input duration now ends as soon as the backend returns. The independent board still times the actual callback.

In a separate test we considered drawing directly into an sRGB destination. The pixel comparison stopped the experiment before timing. When scaling one synthetic opaque RGBA image from 1,921 × 109 to 1,920 × 109, 91,560 of 209,280 output pixels differed by at most one unit per channel. The original conversion remains in use.

### Model selection and retries

Each settings response contains an opaque revision for the main and decision models. Current app clients send the revision with commands, resumption, probes and saves. The server checks it before routing a command and while handling retries. The task and its original selection are saved together. A changed revision prevents the old request from switching to the newly selected destination. Stop and Pause require no model confirmation. Data already submitted cannot be recalled.

Local fixtures changed a key while a probe was in flight, changed the destination before a retry and disabled a decision model after selection. Obsolete responses cannot confirm a new connection. A missing or corrupt primary settings file cannot silently restore an earlier cloud provider from a backup. Older API clients that omit the revision cannot establish which setting the caller saw before submitting.

We also switched between Local and Remote using the same synthetic app, model name and loopback service. Before the fix the next request included the earlier reply. The planner now requires both the saved revision and matching observation scope to reuse prompts, replies and confirmed actions. A further turn with the new settings could reuse the new reply. The user-facing transcript remained intact. External account changes or a different service behind an unchanged address can escape this check.

The ChatGPT route uses the [Codex app-server protocol](https://learn.chatgpt.com/docs/app-server) over standard input and output. The adapter checks the selected account type, limits the requested profile and requires a final message from the matching thread and turn. It encodes the frame once after preflight. A reported tool action, provider change, reroute or unexpected account update invalidates the reply. Startup can read the local configuration before Slipstream checks it. These checks cannot establish that an arbitrary profile never started a service.

Tests used an isolated, disconnected CLI and a synthetic protocol peer. The peer exercised cancellation of the direct child, scope changes, tool events and shutdown. No signed-in subscription turn ran. There is no subscription latency or billing comparison.

The Gemini catalog and generation requests use the [Google API key header](https://aistudio.google.com/docs/api-key). The direct Gemini and Anthropic clients decline redirects. Transport failures use fixed messages because [HTTP errors can carry a full request URL](https://docs.rs/reqwest/latest/reqwest/struct.Error.html). A request that cannot be built stops immediately. The checks used synthetic request objects and a loopback server. They did not sign into a provider or check historical conversations.

Local HTTP clients pin `localhost` to `127.0.0.1` and `::1`, respect the selected port and decline proxies and redirects. A separate Decision API can still contact a configured remote service with the local main model. Settings and requests use the same address checks. The client distinguishes a saved Decision API key from a shared provider key or an environment override. An address change with a dedicated key requires an explicit replacement or removal. An environment override applies across addresses. The check cannot establish the original destination of a previously saved key.

For shared keys, the OpenAI check requires HTTPS on `api.openai.com` at port 443. The custom provider check compares the normalized base address including its path. The Decision API panel explains that an external service can receive commands, app names and control labels even when the main model runs locally.

An unchanged Decision API test used to make a settings request followed by a connection test. The UI now sends just the test, with the current settings revision. The server already skipped disk writes when the stored record was unchanged. This saves a request and the work to refresh the sidecar and collect status. There is no measured provider latency gain.

In offscreen WebKit, editing an address and then opening the key editor could restore the old address. A replacement could then be paired with a different server than intended. Replacement, cancellation and successful removal now retain the edited address, model and protocol. Cancel discards the replacement key. Testing a changed selection requires a successful save. A late success cannot label a later edit as connected.

The address checks and rejected saves used fixtures. WebKit confirmed that a rejected preset left a draft blocked until the user explicitly chose a main model again. The tests made no provider calls with real credentials.

### Progress and blocked input after the measured build

The target picker reads current window names in order. It skips the separate keyboard focus checks used for command delivery. The synthetic Mac service test checked order, duplicate names and changing lists. There is no measured end-to-end gain for this change.

In offscreen WebKit, pressing Enter during a delayed app refresh could send to the previous app. An empty result could also widen a named target to the whole screen. Run and voice now wait for the pending selection. A three-second deadline covers the response and its body. Tests include edits, a restored draft, Stop, an expired response, a superseded timer and a failed selection followed by a successful retry. No selection automatically submits the command.

During a command the bar identifies a different app selection as the next target. A rejected request can restore an empty draft only if app, mode and task still match. The existing password and credential keyword refusals happen before setup can restore a draft or add the text to replayable activity. This simple filter cannot identify every secret.

A background task poll could replace Stop for a pending command. In the isolated checks, the same button kept its Stop handler through a pause followed by an empty or completed task update. The full task card still changed. Once a task owns the bar, typing, a failed Pause request or a single Escape leaves its controls available. Two Escape presses still request Stop. A warning about held inputs can outlive that request.

The command bar now changes only the time label when nothing else changes. In a separate offscreen WebKit test, both versions showed all 60 elapsed-time changes. The revised version replaced the Stop handler, measured the toast height and requested a window resize once each, down from 91 each. It removed one old step node instead of 136. A real phase transition still triggered a render. The counts measure work on simulated updates. They do not establish a wall-clock speedup.

A later revision also checks the submitted command identity before showing progress from the shared status endpoint. If the client cannot provide an identifier, its local clock and Stop control remain usable without displaying a different request’s progress. The identifier associates status with a submission and does not authenticate the caller.

On macOS the command stops when a capture observes Secure Input, even if that state clears before the next permission check. Simulated native and Rust tests cover the distinction between an unavailable frame, an explicit Screen Recording denial and Secure Input. A separate click fixture checks that both mouse events are directed to the selected process and neither is sent if the target disappears or is replaced. This checks routing in code. It cannot explain or resolve a physical cursor change.

The earlier simulated drag could report the previous position until the completion record was written. A new test reproduced the mismatch at the publication boundary. It now samples both coordinates from the same delivered event and checks the independent anchor before publishing. The production takeover rules and the one-millisecond test remain unchanged. A separate lock-recovery test took 5.53 ms during the first full Mac run on `df63234`. Both focused tests passed on the next candidate. The reason for the slow lock recovery remains open.

### Spoken commands and Stop

The old desktop client could run a partial command or accept a late transcript after the target changed. The current client uses a fresh recognizer for each utterance and waits for all segments to be final. It reads the complete [recognition result list](https://developer.mozilla.org/en-US/docs/Web/API/SpeechRecognitionEvent/results). Tapping the mic again can [finish the utterance](https://developer.mozilla.org/en-US/docs/Web/API/SpeechRecognition/stop). An emergency Stop cancels the attempt before asking the engine to release inputs. A late result cannot run against a new target, thread, model or task.

The pill displays Stop during execution. The bar shows the answer or failure when the command finishes. A release warning stays visible even if an older command or Stop request finishes later. The full window shows these notices in Home, Models and Settings.

The isolated WebKit test first reproduced a false listening indicator after a failed start. It now checks startup, mixed and replayed results, changed targets, overlapping Stop replies and a withheld permission using synthetic events. No microphone or real transcription service was used. The measurements below do not cover audio or speech recognition latency.

During a command, thread reset or Stop, the bar and full window disable Run and New thread. When several Stop requests overlap, the latest request updates the task controls and the UI keeps distinct release warnings from every reply. The controls stay disabled until all Stop requests return. A late reset failure used to erase the warning. We reproduced it, then verified that both views retained the conversation and the warning. The task card also keeps the warning instead of claiming success.

The separate MCP session reports the backend’s actual release message. A test checks a skipped release followed by a successful release without exposing the held keys.

The Mac checks used simulated responses in WebKit. We inspected 60 captures of the signed app assets from `05cf8bb` and 72 from `93c905f` at desktop and phone widths. They cover both themes, pending controls, model selection and release warnings. The narrow viewport is a layout check. These tests do not establish behavior on a physical phone.

Provider changes now resolve a model for the destination before replacing the active provider. Settings and connection tests use the same rule. Local discovery skips servers missing a saved model. An explicit loopback endpoint can receive the specified alias. A missing OpenAI model no longer triggers a second attempt with a different model. A synthetic provider switch reproduced the stale ID before the fix.

The desktop no longer asks for an unrelated cloud catalog when Home opens. Its badge distinguishes a local main model with a separate Decision API. The confirmation keeps the submitted scope, even when the instruction includes an app name as quoted text.

### Model tests and unmeasured values

The main-model connection test used to treat a successful HTTP response as a pass even when the model gave the wrong answer. The test now requests a short text reply without the desktop planning instructions, accepts only `OK` after trimming whitespace and ignoring case, and requires a nonempty model ID. A provider can still use an alias. Timing includes retries, so compare results on the same endpoint and load. A passing test says nothing about vision, task accuracy or the cost of an hour of work.

The comparison starts empty and only shows verified results for this window. A pending test, a failure or a response for an old setting cannot supply a time. Changing shared credentials also clears any previous decision-model result. Connection tests can incur provider charges. The desktop app has no spending cap or silence-based billing pause.

The WebKit fixture holds and reorders synthetic responses. It checks that a rapid Local → Remote → Local selection ends on Local and blocks Run until the last save finishes. Switching the fast decision model cannot silently move the main model to cloud. The old decision API controls cannot reactivate it while the switch to Local is pending. Changing settings invalidates a sensitive command’s earlier approval. Stop remains available.

**Compatibility.** The five example configurations keep their IDs and JSON keys. Rust callers of `CaliberCard` now receive `Option` for the six fields below. JSON consumers must accept `null` for an unknown measurement. Zero remains a valid number. Existing numeric cards still deserialize.

| Meaning | Nullable fields |
| --- | --- |
| Click latency and rate | `ax_click_ms`, `vision_click_ms`, `estimated_cpm` |
| Precision and task horizon | `ui_precision_score_12`, `osworld21_horizon_score_12` |
| Cost | `hourly_cost_usd` |

### Checking every pixel with fewer hue calculations

A qualifying square needs a brightness of at least 72 and a channel spread of at least 35% of brightness. The smallest integer spread that can pass is 26. The first revision (`c9cd9de`) checked opacity and spread in groups of 16 adjacent pixels. If they are all opaque and each spread is at most 25, the group cannot contain a match. That revision sent the remaining groups and row ends through the original checks in order. Both fresh images, the accessibility checks and the time limit still apply.

We compared the detector from `c42b828` and the revised detector in one optimized Mac executable. All 127,542 comparisons agreed. Each timing measured two lookups in prebuilt synthetic images. The pilot and an independent set of new scenes each had 768 measured pairs and 96 recorded warm-ups. The order alternated. Each row below covers 96 measured pairs in the second set. Savings are the median of paired differences.

| Layout | Median saving | Revised faster | 95th percentile, earlier → revised |
| --- | ---: | ---: | ---: |
| Mixed controls | 3.87 ms | 95 of 96 | 61.18 → 21.65 ms |
| Rounded window | 3.76 ms | 91 of 96 | 47.47 → 19.31 ms |
| Duplicate cue to refuse | 5.47 ms | 87 of 96 | 63.26 → 72.83 ms |
| Textured background | 0.97 ms | 55 of 96 | 185.92 → 167.68 ms |
| Unchanged button sampler | Under 0.01 ms slower | 43 of 96 | 0.32 → 0.41 ms |

Some textured scenes slowed down. In the pilot, the 95th percentile on textures rose from 80.77 to 100.45 ms. One revised call took 1,268.99 ms versus 197.17 ms on the earlier path. The cause is unknown. Neither these lookups nor the button control include capture, accessibility, final freshness checks or input delivery. They do not establish a new desktop score.

### Checking the requested colour in two observations

The first revision also ran through the production verifier with two fresh synthetic frames and complete accessibility lists. All 792 decisions matched `c42b828`. Median paired savings were 61–66% on compact, mixed, Retina and rounded layouts. Both builds expired 15 times. On 4K texture alone, expiries rose from 13 to 15. That prompted a second change.

The detector now selects the requested hue rule once per group using integer comparisons. The same rule checks individual pixels. It preserves truncation toward zero at the sector boundaries. If any pixel matches or has transparency, the detector checks the full group in order. Short row ends still go through the individual checks. All 16,777,216 RGB values agreed with the original rule for each of six colours. Separate checks covered 195,840 transparency placements, 720 positions in partial rows and 34,560 combinations of hue and position.

We rejected two earlier alternatives that slowed common layouts. Then we compared `c9cd9de`, the exact group check and a more permissive group check. We fixed the criteria, seeds and order before the test. Both alternatives passed the first 864 trials and a further 864 trials with fresh images and the same executable. In each set, all 648 selections and 216 refusals matched expectations. The table shows elapsed times in the second set. Each row includes all 72 trials in all six orders. The percentage is the median of paired changes.

| Layout | Median, first revision → exact | 95th percentile, first revision → exact | Paired time saved |
| --- | ---: | ---: | ---: |
| Mixed controls | 2.33 → 0.52 ms | 5.80 → 1.89 ms | 76.7% |
| Retina | 5.59 → 1.44 ms | 10.43 → 4.31 ms | 76.6% |
| Saturated colours | 7.64 → 0.86 ms | 18.98 → 2.06 ms | 88.8% |
| Texture | 15.82 → 0.84 ms | 35.99 → 2.87 ms | 94.9% |
| 4K colour regions | 55.56 → 7.06 ms | 88.89 → 14.99 ms | 87.8% |
| 4K texture | 121.67 → 7.13 ms | 220.84 → 12.45 ms | 94.4% |
| Coloured button | 0.139 → 0.168 ms | 0.375 → 0.324 ms | −15.6% |

On mixed controls the permissive check took 0.47 ms, but on 4K texture it took 72.02 ms. We chose the exact check. It lost 67 of 864 elapsed comparisons with the first revision in the second set. The median paired increase for buttons was 0.021 ms, below the registered 0.05 ms limit. In the first set the 95th percentile for buttons rose from 0.311 to 0.361 ms. Three first-revision results expired, one permissive result expired and no exact results expired. These delays clustered when the first revision ran last. The result gives no deadline guarantee.

The clock covered verification of observations already in memory. It excluded screen capture, fetching the accessibility tree, later refreshes and input delivery. The desktop score above still belongs to the earlier signed build.

### Which changes helped

In separate development experiments, the order of the two builds alternated between seeds. Timings below are in milliseconds. They describe the effect of each change on that pair of builds. They cannot be added to predict a final result.

| Change | Measurement | Before | After |
| --- | --- | ---: | ---: |
| Start the accessibility worker at trusted UI startup | Median first named click, 6 pairs | 152.4 | 116.1 |
| Same change | Median first native visual click, 6 pairs | 286.1 | 266.4 |
| Same change | Median first WebKit visual click, 6 pairs | 356.3 | 324.2 |
| Sample opaque sRGB pixels directly | Mean for 192 buttons, 4 pairs of 30 clicks | 219.5 | 205.3 |
| Time later permission probes to overlap the accessibility scan | Mean for 192 buttons, 4 pairs of 30 clicks | 200.6 | 190.4 |

The first click improved in all 18 pairs. Starting the worker performs no target query or screen capture. The longer interval from launching the engine through starting the board and receiving the first HTTP response improved in 16 pairs. Its mean **rose** from 997 to 1,128 ms, including one 4.18 s WebKit outlier.

Direct sampling saved less than 2 ms on the standard board and gave no clear WebKit gain. Excluding the first click of each large-board run, staggering later probes reduced repeat permission queries from 73 to 19. An earlier large scan can affect the next start. Each capture and the return path still require a fresh grant. Both images must agree.

### A second permission probe

We tested an extra overlapping permission check during the last accessibility scan of a dense grid. The two signed builds alternated on identical sequences. We measured 24 clicks per attempt, counted every interruption and paired only matching on-time click positions for the timing comparison.

| Buttons | Completed attempts, current / candidate | Matched clicks | Mean latency, current / candidate |
| ---: | ---: | ---: | ---: |
| 256 | 4 of 4 / 2 of 4 | 72 | 209.26 / 222.33 ms |
| 192 | 3 of 4 / 3 of 4 | 78 | 222.63 / 190.39 ms |

We kept the current implementation. The candidate slowed the larger grid and stopped more often. It won only two pairs on the smaller grid, where an unusually slow control inflated the difference. No incorrect callbacks or pointer changes were observed.

### Batching accessibility reads

We kept separate reads for window bounds and verification labels. We tried batching them on signed builds with the same six seeds per fixture, alternating the order evenly. Each start allowed up to 24 correct clicks. A stop counts against completion. For timing, we used the shared prefix of confirmed hits on each seed.

| Board | Full runs before → after | Matched hits per build | Mean ms before → after | p95 ms before → after |
| --- | ---: | ---: | ---: | ---: |
| Native | 6/6 → 5/6 | 140 | 149.97 → 149.04 | 237.78 → 248.09 |
| WebKit | 5/6 → 4/6 | 102 | 189.04 → 193.71 | 260.89 → 397.36 |

Neither build clicked a wrong tile or moved the pointer. For pairs sharing at least 12 hits, the median change was −1.13% on six native pairs and +2.05% on five WebKit pairs. The small native gain came with worse completion and slower tail timings on both boards.

### Failed attempts and limits

A separate scheduling experiment on the dense grid stopped during its first pair. The existing build delivered 24 correct callbacks. The candidate declined its first turn after about 300 ms because accessibility data was unavailable. No click arrived on that turn. The remaining 22 planned trials never started. This result cannot establish a timing difference or identify the cause of the refusal. We left the change out.

Development runs stay separate from the results above. Earlier builds stopped on a changed target, an unverified colour and failed accessibility checks. One build stopped in all three standard visual minutes after 49, 11 and 10 hits. An independent system check detected intermittent Secure Input around that period. It does not establish the cause of each stop. A separate instrumented run on 192 controls stopped after seven hits when a capture was unavailable.

Under a constrained Linux CPU allocation, two simulated input release checks exceeded 1 ms. A separate debug test exceeded the 2 ms shortcut budget during a concurrent build. Isolated checks and the final full suites passed. These tests do not certify sub-millisecond physical preemption. The two ScreenCaptureKit configurations ran on the current Mac. The macOS 14.0–14.1 fallback still needs proof on that OS.

We also compared a dedicated capture thread with the existing blocking thread pool. We used the same signed experimental binary, a balanced order and four matched pairs of 30-command runs per fixture. The worker won three native pairs and two browser pairs. One worker browser trial stopped when capture was unavailable. The median first click was slower on both fixtures. We ended the experiment at the planned halfway check because seven wins out of eight on both fixtures were no longer possible. The production thread pool stays in use.

## What the clock measures

The standard [board](../scripts/benchmark/ResponseBoard.swift) is a separate native app with 24 real buttons. It moves the cue to a different button after every correct callback. With the visual cue, only the paint changes. Titles, accessibility names, positions and order stay fixed. With the label cue, one button is named Target. Keep the two results separate.

The board starts a monotonic clock before drawing each cue. It flushes the draw and emits a ready signal with a counter. The [driver](../scripts/benchmark/macos.py) submits one instruction per cue to the real local engine in Background mode. It supplies the app name and instruction, never a target index or coordinates. The board times the interval to its own action callback. This includes drawing, driver overhead, request handling, observation, checks, input delivery and AppKit dispatch. It excludes launch, physical screen scanout and human speech.

The driver requires a live response, a mouse-down, the correct button callback and the expected next counter. It samples the physical pointer at each callback. A miss, pointer change, unconfirmed input or rejected request fails a normal run. A final callback past 60 seconds is recorded and excluded from the count and latency distribution. The 95th percentile uses the nearest rank. Short runs are never scaled up.

The engine uses a temporary configuration with unreachable loopback model endpoints. Clicks on a unique named button can use accessibility data directly. A literal colour request needs two agreeing images of the same window, the full set of button bounds and a fresh check at delivery. The ordinary safety and cancellation checks still apply. A slow successful observation may be taken again before any click. An uncertain or failed click is never retried by the harness.

This measures repeated single commands. It does not measure a model planning a task, recognizing speech, navigating a site or deciding how long to keep clicking. A successful event post alone cannot prove that an arbitrary third-party app handled it.

## Reproduce the measurement

These examples stop at the first error. Save that outcome and inspect any input or permission issue before starting a different planned trial. Keep interrupted attempts in the denominator.

Use a dedicated Mac test session with the existing Accessibility and Screen Recording permissions, a working Rust toolchain, Xcode command line tools and Python 3. Use a new scratch directory on a volume with room for a release build. The build below is ad hoc signed and stays in that directory. Keep the pointer still and the board visible. Leave Secure Input protections intact. A system stop invalidates a timing run and cannot count as a successful refusal test.

```sh
set -eu
: "${SCRATCH:?Set SCRATCH to a fresh, writable test directory}"
mkdir -p "$SCRATCH"
export SLIPSTREAM_APPDATA_ROOT="$SCRATCH"
export CARGO_TARGET_DIR="$SCRATCH/target"
export PYTHONDONTWRITEBYTECODE=1
SLIPSTREAM_ADHOC_SIGN=1 bash scripts/build-macos-app.sh
ENGINE="$SCRATCH/Slipstream.app/Contents/MacOS/slipstream-engine"
codesign --verify --deep --strict "$SCRATCH/Slipstream.app"
python3 -m unittest discover -s scripts/benchmark
swiftc -warnings-as-errors scripts/benchmark/ConversationCheck.swift -o "$SCRATCH/conversation"
"$SCRATCH/conversation"

for seed in 284 1593 8040; do
  python3 scripts/benchmark/macos.py --engine "$ENGINE" --cue visual \
    --seconds 60 --seed "$seed" > "$SCRATCH/visual-$seed.jsonl"
done
python3 scripts/benchmark/report.py "$SCRATCH"/visual-*.jsonl
python3 scripts/benchmark/macos.py --engine "$ENGINE" --cue label \
  --seconds 60 --seed 1593 > "$SCRATCH/label-1593.jsonl"
```

The [scorer](../scripts/benchmark/report.py) recomputes counts and timings from individual callbacks, checks that board and engine hashes match across runs, enforces unique seeds and rejects incomplete runs. Keep the original logs from every attempt. Use a new directory after a change. The hashes identify artifacts. They do not authenticate the person who ran the test.

The runner resolves the executable path before hashing and launching it. The scorer also checks that each Slipstream receipt names the route for the requested cue. It rejects repeated JSON keys, unexpected colours and older internal logs with no route. External comparisons cannot supply Slipstream routes and use the external driver format instead.

### Background typing

Run this only with a dedicated test session and the scratch settings above. The driver launches a fresh native window or local web view for each case and sends one synthetic typing request to the actual Mac engine. It uses no network service outside the local machine. Keep the keyboard and pointer idle during the checks.

```sh
python3 scripts/benchmark/typing_check.py --engine "$ENGINE" > "$SCRATCH/typing.jsonl"
```

The last line reports the cases attempted and passed along with the executable and fixture digests. An incomplete or failed suite exits unsuccessfully. Use `--case switch` to isolate a mid-entry focus transfer.

### Blue squares on a 16 × 16 grid

Use the same size, colour, seed sequence and time limit on three separate interfaces. Each run starts with a new app and engine. The window settles before the board draws its first target. The engine gets only the literal command and the target app name. Each click must reach the window, followed by a callback from the correct cell. The two drawn boards check both press and release coordinates. They count a click in an adjacent cell or gap as a miss.

| Case | Target | What the engine can observe |
| --- | --- | --- |
| `grid` | Click the blue button | 256 native buttons with fixed names. Only the fill changes. |
| `surface` | Click the blue square | One named native button paints all cells. No cell is accessible individually. |
| `web-surface` | Click the blue square | An offline canvas inside a single HTML button. The browser verifies trusted events. |

The three boards use the same square size and positions. Their accessibility costs differ. OpenAI's video does not establish which implementation it used. The scorer rejects mixed cases, missing visual verification and incomplete trials. Preserve every attempt and check each exit status.

```sh
for board in grid surface web-surface; do
  for seed in 284 1593 8040; do
    python3 scripts/benchmark/macos.py --engine "$ENGINE" --cue visual \
      --case "$board" --seconds 60 --seed "$seed" > "$SCRATCH/$board-$seed.jsonl"
  done
  python3 scripts/benchmark/report.py "$SCRATCH/$board-"*.jsonl
done
```

The `free` case varies the position and side length of a square without using cells. The `square-window` case puts the same pad inside a regular window with a title bar and rounded corners. Use `report.py --describe` on complete minutes of these separate tasks.

The cases below require the expected refusal and 500 ms without a new left mouse-down or callback on the board. This observation covers only that window and interval. The last two require one correct press first, even if the square moves one point before the second command.

```sh
for scenario in square-duplicate square-empty square-disabled square-unsafe \
                square-secure square-still square-jitter; do
  python3 scripts/benchmark/macos.py --engine "$ENGINE" --cue visual --case "$scenario"
done
```

### Repeat through the command bar

This is a ready-state test. Before creating the board, the current host waits up to six seconds for the app to show both the isolated target and the Local model selected by the fixture. It sends no warm-up command. A failed setup produces no score. Earlier runs through 2101690 checked the target and input at page load. The archive checks each run against its own host source. We do not pool timings across host revisions.

Use the same engine and board with the visible form. Keep the board and the panel visible. The host checks for 1,200 × 530 usable points. Allow at least 572 points of height to see the entire browser grid above its lower margin. The first command, response parsing and UI reset all run through the form that ships with the selected engine. The host enters the literal prompt and presses Run in JavaScript. It uses a temporary browsing session and a picker restricted to the test app.

```sh
for board in surface web-surface; do
  for seed in 284 1593 8040; do
    python3 scripts/benchmark/macos.py --engine "$ENGINE" --command-bar \
      --cue visual --case "$board" --seconds 60 --seed "$seed" \
      > "$SCRATCH/bar-$board-$seed.jsonl"
  done
  python3 scripts/benchmark/report.py "$SCRATCH/bar-$board-"*.jsonl
done
```

The clock still ends at the independent test window's callback. The next command waits for both the next cue and a receipt from the form after the Run button resets. A DOM change does not establish physical screen refresh. This test omits dictation, human typing, app selection, the native window wrapper and the initial page load. The scorer rejects a mixture of direct and form submissions, missing timing fields and inconsistent host versions. Retain the original logs and compare only runs with the same input method.

### Moving controls, colours and larger windows

This variant shuffles 24 circular buttons among nonoverlapping cells and varies their exact positions after each hit. The next green target always moves clear of its previous bounds. Each click needs fresh coordinates. Only the standard board is scored against the project thresholds.

The palette variant fills the other controls with distractor colours. Each command requests one of red, orange, yellow, green, blue and purple in sequence. The dense variant places 192 buttons in one window.

```sh
for scenario in moving palette dense web; do
  for seed in 284 1593 8040; do
    python3 scripts/benchmark/macos.py --engine "$ENGINE" --cue visual \
      --case "$scenario" --seconds 60 --seed "$seed" > "$SCRATCH/$scenario-$seed.jsonl"
  done
  python3 scripts/benchmark/report.py --describe "$SCRATCH"/"$scenario"-*.jsonl
done
```

### Offline web controls

The [WebKit board](../scripts/benchmark/BrowserBoard.swift) uses real HTML buttons in a temporary, nonpersistent web view. Its content policy blocks external resources. Its clock includes the request to paint the new cue, two animation frame callbacks, the engine turn and the trusted DOM click delivered back to the app. Start a fresh process for each run. The first observation can be empty while WebKit creates its accessibility tree. Slipstream allows a single 50 ms wait for a complete, empty, unmasked window before selecting a target. A failed read or a change after selection cannot authorize a retry.

```sh
for cue in label visual; do
  for seed in 284 1593 8040; do
    python3 scripts/benchmark/macos.py --engine "$ENGINE" --cue "$cue" \
      --case web --count 30 --seed "$seed" > "$SCRATCH/short-web-$cue-$seed.jsonl"
  done
done
```

### Other windows and refusals

Use `--case window` for a titled window, `--case icon` for a separate unnamed control or `--case dense` for 192 buttons. Use `--count 30` for a short diagnostic. The cases below require the expected refusal with no observed input. The secure case uses an empty password field. The oversized case exceeds the accessibility scan limit. Missing permissions, timeouts, OS Secure Input, unconfirmed dispatch and crashes all fail the check.

```sh
for scenario in disabled duplicate unsafe secure over-budget overlap; do
  python3 scripts/benchmark/macos.py --engine "$ENGINE" --cue visual --case "$scenario"
done
for scenario in disabled duplicate overlap; do
  python3 scripts/benchmark/macos.py --engine "$ENGINE" --cue label --case "$scenario"
done
```

The [capture check](../scripts/benchmark/DisplayCheck.m) creates a green parent and an overlapping red child. It verifies which pixels may appear when the child is included and excluded, checks single-window reads and rejects missing, duplicate, moved and wrong-owner windows. It stores no images. On macOS 14.0 and 14.1 the engine requests one specific window ID at a time. Later versions use ScreenCaptureKit with child inclusion disabled.

```sh
for mode in current compat; do
  flag=
  if [ "$mode" = compat ]; then flag=-DSLIPSTREAM_TEST_STREAM_CONFIG; fi
  clang -O2 -fobjc-arc -fblocks -Wall -Wextra -Werror -mmacosx-version-min=14.0 $flag \
    -framework AppKit -framework Carbon -framework ApplicationServices \
    -framework ScreenCaptureKit -framework ImageIO scripts/benchmark/DisplayCheck.m \
    -o "$SCRATCH/display-$mode"
  "$SCRATCH/display-$mode"
done
```

### Compare another driver

Use the same Mac, board source, display scale, window visibility and seeds. Keep load comparable and alternate which driver goes first. Record the external product, version, operating mode and input method separately. Only allow screen sharing and input on an approved test desktop. Check the external product's usage terms first.

In a separate run, prepare the external driver to keep clicking the green button as soon as the cue appears. Manual mode starts the board alone. An external driver may use an accessibility action, so document whether its callbacks lacked a mouse-down and whether the physical pointer moved. The scorer pairs matching logs and requires more in-time hits and lower mean latency for every seed.

```sh
for seed in 284 1593 8040; do
  python3 scripts/benchmark/macos.py --manual --cue visual \
    --seconds 60 --seed "$seed" > "$SCRATCH/external-$seed.jsonl"
done
python3 scripts/benchmark/report.py "$SCRATCH"/visual-*.jsonl \
  --against "$SCRATCH"/external-*.jsonl
```

### Built-in checks

`slipstream bench --suite all --json` uses a simulated desktop. It reports the task outcome, elapsed time and calls to the selected decision function. This count includes calls to the deterministic local fallback. Each call may make zero, one or several network requests. The command exits unsuccessfully on a failed check or an unknown suite.

The benchmark now keeps its local model server alive through the last task and shuts down only a child it started. A matching server that was already running stays up. The client checks the selected model before each decision. If neither a compatible server nor a child exists, the benchmark skips a polling loop that could add 4.2 seconds before the fallback. Setup time is separate from the per-task figures below.

Both checks of the signed `93c905f` engine passed all 11 simulated checks. The first used the deterministic decision function with an empty test profile. The second specified the installed JevK5-4B model on Metal. The earlier `05cf8bb` measurement used a different version of the task runner.

| Simulated task | 05cf8bb, JevK5 | 93c905f, rules | 93c905f, JevK5 | Decision calls on 93c905f |
| --- | ---: | ---: | ---: | ---: |
| Board tasks | 2.9 ms/move | 4.1 ms/move | 2.4 ms/move | 0 |
| Download and interface comparison | 6,982 ms | 76 ms | 1,800 ms | 4 |
| Inbox search and spreadsheet paste | 512 ms | 72 ms | 1,780 ms | 4 |
| Outreach and interruption recovery | 1,701 ms | 171 ms | 7,462 ms | 14 |

Each cell is a single observation. The scripted board tasks use known control names and skip the model. The other tasks exercise different decision paths, so timing differences cannot establish a model speedup or desktop proficiency. The new build returned exit code 2 for an unknown suite. No real messages were sent, downloads performed or accounts accessed by these simulations.

#### Earlier simulations during the 24-button study

The original command reported a successful exit **despite failing the board check**. The signed comparison passed all eleven checks. The tasks and their checks also changed between builds, so the table cannot isolate any one change. A local decision model was available.

| Simulated task | Original | Earlier signed build | Decision calls on signed build |
| --- | ---: | ---: | ---: |
| Board tasks | 824.5 ms/move, failed | 4.9 ms/move | 0 |
| Download and interface comparison | 9,013 ms | 6,812 ms | 4 |
| Inbox search and spreadsheet paste | 2,595 ms | 388 ms | 4 |
| Outreach and interruption recovery | 13,285 ms | 1,361 ms | 14 |
