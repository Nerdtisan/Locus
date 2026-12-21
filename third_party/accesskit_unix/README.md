# `accesskit_unix` shim (not real code)

This folder is a **shim**: a crate named `accesskit_unix` with the same public API as
AccessKit's Linux adapter, where every method does nothing. It is not a fork.

**Why it exists:** Locus turns on eframe's `accesskit` feature for screen readers (#642),
and that always pulls in `accesskit_unix`. The real crate depends on zbus 5, whose
`zvariant`, `zvariant_derive` and `zbus_names` are unmaintained (RUSTSEC-2026-0370, -0372,
-0371) with no compatible upgrade. Cargo's `[patch.crates-io]` in the root `Cargo.toml`
swaps in this crate instead. `deny.toml` needs no exception.

**What it costs:** no screen reader support on Linux. Windows and macOS use their own
adapters and are not affected.

**When to remove it:** once `accesskit_unix` is on zbus 6 or later. Tracked in
Nerdtisan/Locus#761, which lists the steps. Don't add code here.
