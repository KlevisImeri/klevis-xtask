# klevis-xtask

Shared `cargo xtask` library for building, packaging RPMs, and publishing GitHub Releases across Rust CLI repositories.

## Usage in a project

1. Add `xtask` to the workspace in the project root `Cargo.toml`:

```toml
[workspace]
members = ["xtask"]
default-members = ["."]
```

2. Add `.cargo/config.toml`:

```toml
[alias]
xtask = "run --package xtask --"
```

3. Add `xtask/Cargo.toml`:

```toml
[package]
name = "xtask"
version = "0.1.0"
edition = "2024"
publish = false

[dependencies]
anyhow = "1"
klevis-xtask = { git = "https://github.com/KlevisImeri/klevis-xtask", tag = "v0.1.0" }
```

4. Add `xtask/src/main.rs`:

```rust
fn main() -> anyhow::Result<()> {
    klevis_xtask::Config::new().run()
}
```

Optional customization:

```rust
fn main() -> anyhow::Result<()> {
    klevis_xtask::Config::new()
        .musl(true)
        .rpm_requires(["git"])
        .require_tool("make", ["--version"])
        .pre_check("make", ["verify-lean"])
        .run()
}
```

## Commands

```sh
cargo xtask package                      # Build target/rpm/<name>.<arch>.rpm locally
cargo xtask install-rpm                  # Build RPM and install/upgrade with sudo dnf
cargo xtask deploy patch                 # Check, bump patch, build RPM, tag, push, publish Release
cargo xtask deploy minor                 # Check, bump minor, build RPM, tag, push, publish Release
cargo xtask deploy major                 # Check, bump major, build RPM, tag, push, publish Release
cargo xtask deploy patch --install       # Same, plus install/upgrade the built RPM via dnf
```
