# Soak test: will Sentravue run unattended for weeks?

A soak test runs Sentravue the way the CCTV desk uses it, for days, and
checks that nothing grows without limit and that it stays up. Unit and
simulator tests cannot answer this; only a long run on the real
workstation with real cameras can.

**Status:** not yet run. Nothing in this document has been measured.

## What is needed

- The workstation that will run Sentravue (or one like it), on the camera
  network, with the installed release build.
- Real recorders: at least 16 cameras, mixing Dahua and Hikvision.
- Node.js on the workstation, only for the monitor script (it reads
  process information and the log folder; it changes nothing).
- Power settings: the PC must not sleep. Windows Update reboots should be
  paused for the run, or noted, because they end the test.

## Set-up

1. Install Sentravue (choose "anyone using this computer"), sign in, and
   import the recorders (SmartPSS / iVMS lists, or add them by hand).
2. Open Live View with a 16-tile grid of cameras from several recorders
   (sub streams, as in normal use). Leave it on screen.
3. Optional, to cover more: enable continuous local recording for two
   cameras, and leave the Events page open in a second window if used.
4. In a terminal on the workstation, from the Sentravue source folder:

   ```
   node scripts/soak/monitor.mjs --hours 72 --interval 300 --out soak-72h.csv
   ```

   It prints one line every 5 minutes and writes the CSV.

## Runs

| Run | Length | Purpose |
|---|---|---|
| 1 | 72 hours | Find leaks and crashes early |
| 2 | 7 days | Evidence for unattended operation over a month |

During run 2, on purpose, unplug one recorder for 10 minutes and switch
it back on; reboot another recorder once. The cameras must come back by
themselves (see "stream reconnections" and "device status" in the CSV).

## Reading the result

At the end (or with `node scripts/soak/monitor.mjs --summary soak-72h.csv`)
the monitor prints a verdict:

| Check | Pass when |
|---|---|
| Application up | running in every sample, no restarts |
| Panics | none in the log |
| Engine memory (private) | grows less than 20 MB/day after the first hour |
| WebView2 memory (private) | grows less than 60 MB/day after the first hour |
| Handles (engine + WebView2) | grow less than 500/day |

Also look at:

- **stream_reconnections**: should rise only when cameras or the network
  actually dropped, not steadily.
- **log_errors**: each one deserves a look in `%ProgramData%\Sentravue\logs`.
- **Your eyes**: are all 16 tiles still playing at the end? Is the
  picture still current (clock in the camera's on-screen time)?

A clean 7-day run with flat memory is reasonable evidence for 30 days.
Anything less is a guess.

## Known limits of the monitor

- It measures the memory Windows reports per process; it cannot see
  inside WebView2 (for example how many video decoders are open).
- It does not detect a frozen picture by itself; check the tiles.
- The thresholds are generous on purpose: they catch leaks, not noise.
  If memory grows slowly but steadily, the trend in the CSV tells more
  than the pass/fail line.
