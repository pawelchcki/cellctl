# Test fixtures

Each `mtk-fm350-*.log` is a real `mtk_main.py` run, distilled to the
preloader-printed identification fields. Used by `tests/upstream_compat.rs`
as ground truth: the test parses the log, synthesizes the BROM byte stream
that would yield those exact field values, and asserts our decoder produces
the same `Identity` / `TargetConfig`.

## Why no raw byte captures?

The companion `usb-bus2-*.bin` usbmon dumps from the same session were not
useful: they captured the FM350's **normal-mode MBIM/CDC traffic** (bus 2
dev 004, the persistent modem data interface), not the BROM/preloader
channel mtkclient was actually using. Headers like `01 00 00 00 95 00 00
00 24 00 00 00` are MBIM message frames, not BROM opcodes.

To get raw BROM bytes for byte-level replay tests, future captures should
either:

- Run mtkclient with `--debugmode` and `tee` the stdout — it prints every
  TX/RX as hex (`TX: a0`, `RX: 5f`, ...). Or
- Use `usbmon` with `--snaplen 4096` (the default 32-byte cap loses the
  payload) and target the correct USB device path that mtkclient actually
  opens (the preloader VCOM, not the running modem).
