# cpal (vendored)

[cpal](https://github.com/RustAudio/cpal) 0.18.2 from crates.io (Apache-2.0, `LICENSE` beside this file), patched in
through `[patch.crates-io]` in the root `Cargo.toml`. Its examples and dev-dependencies are left out; `Cargo.toml`
says so.

What differs from upstream, all marked `Honeydew (vendored change)` or `(vendored addition)`: upstream opens Android's
AAudio streams in the low-latency performance mode only with its `realtime` feature, fixed at build time. Here it is a
run-time choice, `cpal::platform::set_low_latency` (and `low_latency` to read it), which Honeydew's Android Sound mode
sets (`STABLE` or `LOW LATENCY`, 0.5.6) before it opens its streams:

- `src/host/aaudio/mod.rs`: `configure_for_device` asks for the low-latency mode, and a fixed buffer's callback size,
  only when it is chosen. Otherwise the stream opens as cpal 0.16's did (Honeydew 0.5.3): no performance mode, a
  fixed size sets only the capacity, and AAudio picks the callback size. A stream checks it got the low-latency mode
  (`realtime`'s `RealtimeDenied`) only when it asked for it. The switch starts as the `realtime` feature says.
- `src/platform/mod.rs`: Android's `platform` re-exports the two functions.

Honeydew builds cpal without `realtime`. Other platforms build upstream's code.

To update: copy the new release's `src`, `build.rs` and `LICENSE` here, its `Cargo.toml` without the example targets
and the dev-dependencies, and carry the marked change over.
