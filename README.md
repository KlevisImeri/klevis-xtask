# klevis-xtask

Shared `cargo xtask` library for building, packaging RPMs, publishing Docker images to `ghcr.io`, deploying via SSH `docker compose`, and publishing GitHub Releases across Rust repositories.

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
klevis-xtask = { git = "https://github.com/KlevisImeri/klevis-xtask", tag = "v0.2.0" }
```

4. Add `xtask/src/main.rs`:

For CLI / RPM projects:

```rust
fn main() -> anyhow::Result<()> {
    klevis_xtask::Config::new().run()
}
```

For Docker + `ghcr.io` + SSH compose projects:

```rust
use klevis_xtask::{Config, DockerConfig};

fn main() -> anyhow::Result<()> {
    Config::new()
        .cargo_features(["server"])
        .docker(
            DockerConfig::new()
                .remote("sshkos0", "myapp")
                .remote_dirs(["data"])
                .remote_health_url("http://127.0.0.1:8084/api/health"),
        )
        .run()
}
```

## Commands

```sh
# RPM / CLI release workflow
cargo xtask package                      # Build target/rpm/<name>.<arch>.rpm locally
cargo xtask install-rpm                  # Build RPM and install/upgrade with sudo dnf
cargo xtask deploy patch [--install]     # Check, bump version, build RPM, tag, push, GitHub Release

# Docker / ghcr.io workflow (local build, authenticates via `gh auth token`)
cargo xtask docker-build                 # Build Docker image locally
cargo xtask docker-push                  # Build locally and push :latest to ghcr.io
cargo xtask docker-deploy [--skip-tests] # Test, build, push to ghcr.io, deploy to SSH host via docker compose
cargo xtask docker-release patch         # Test, bump version, push :vX.Y.Z + :latest, tag, GitHub Release, deploy
```
