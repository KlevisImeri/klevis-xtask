use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use toml_edit::{DocumentMut, value};

const USAGE: &str = "\
Usage:
  cargo xtask package                            Build <name>.<arch>.rpm into target/rpm/
  cargo xtask install-rpm                        Build the RPM locally and install/upgrade via dnf
  cargo xtask deploy <patch|minor|major> [--install]
                                                 Verify, bump version, build RPM, tag, push, and publish GitHub Release
  cargo xtask docker-build                       Build Docker image locally
  cargo xtask docker-push                        Build Docker image locally and push to ghcr.io via gh auth token
  cargo xtask docker-deploy [--skip-tests]       Test, build locally, push to ghcr.io, and deploy via SSH docker compose
  cargo xtask docker-release <patch|minor|major> Test, bump version, tag & push, publish ghcr.io (:vX.Y.Z + :latest), GitHub Release, and deploy";

#[derive(Debug, Clone)]
struct ToolCheck {
    program: String,
    args: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ExtraFile {
    pub source: PathBuf,
    pub destination: String,
    pub permissions: u16,
}

#[derive(Debug, Clone)]
pub struct DockerConfig {
    image: Option<String>,
    dockerfile: PathBuf,
    context: PathBuf,
    compose_file: Option<PathBuf>,
    remote_host: Option<String>,
    remote_dir: Option<String>,
    remote_dirs: Vec<String>,
    remote_health_url: Option<String>,
    registry_host: String,
    registry_user: Option<String>,
}

impl Default for DockerConfig {
    fn default() -> Self {
        Self {
            image: None,
            dockerfile: PathBuf::from("Dockerfile"),
            context: PathBuf::from("."),
            compose_file: Some(PathBuf::from("docker-compose.yml")),
            remote_host: None,
            remote_dir: None,
            remote_dirs: Vec::new(),
            remote_health_url: None,
            registry_host: "ghcr.io".to_string(),
            registry_user: None,
        }
    }
}

impl DockerConfig {
    pub fn new() -> Self {
        Self::default()
    }

    /// Override the target image repository (defaults to `ghcr.io/<owner>/<repo>` in lowercase
    /// derived from `[package].repository` in `Cargo.toml`).
    pub fn image(mut self, image: impl Into<String>) -> Self {
        self.image = Some(image.into());
        self
    }

    /// Override the Dockerfile path relative to the repository root (default: `Dockerfile`).
    pub fn dockerfile(mut self, path: impl Into<PathBuf>) -> Self {
        self.dockerfile = path.into();
        self
    }

    /// Override the Docker build context relative to the repository root (default: `.`).
    pub fn context(mut self, path: impl Into<PathBuf>) -> Self {
        self.context = path.into();
        self
    }

    /// Override the compose file copied to the remote host (default: `docker-compose.yml`).
    pub fn compose_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.compose_file = Some(path.into());
        self
    }

    /// Disable copying a compose file during remote deployment.
    pub fn without_compose_file(mut self) -> Self {
        self.compose_file = None;
        self
    }

    /// Configure an SSH host and remote directory for `docker compose pull && docker compose up -d`.
    pub fn remote(mut self, host: impl Into<String>, dir: impl Into<String>) -> Self {
        self.remote_host = Some(host.into());
        self.remote_dir = Some(dir.into());
        self
    }

    /// Subdirectories to create under the remote directory before starting compose (e.g. `["data"]`).
    pub fn remote_dirs<I, S>(mut self, dirs: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.remote_dirs.extend(dirs.into_iter().map(Into::into));
        self
    }

    /// Optional URL probed with `curl -fsS` on the remote host after `docker compose up -d`.
    pub fn remote_health_url(mut self, url: impl Into<String>) -> Self {
        self.remote_health_url = Some(url.into());
        self
    }

    /// Override registry hostname for `docker login` (default: `ghcr.io`).
    pub fn registry_host(mut self, host: impl Into<String>) -> Self {
        self.registry_host = host.into();
        self
    }

    /// Override registry username for `docker login` (defaults to GitHub repository owner).
    pub fn registry_user(mut self, user: impl Into<String>) -> Self {
        self.registry_user = Some(user.into());
        self
    }
}

#[derive(Debug, Clone, Default)]
pub struct Config {
    bin_name: Option<String>,
    musl: bool,
    rpm_requires: Vec<String>,
    required_tools: Vec<ToolCheck>,
    pre_checks: Vec<ToolCheck>,
    extra_files: Vec<ExtraFile>,
    root: Option<PathBuf>,
    cargo_features: Vec<String>,
    docker: Option<DockerConfig>,
}

impl Config {
    pub fn new() -> Self {
        Self::default()
    }

    /// Override the installed binary name (defaults to `[package].name` in `Cargo.toml`).
    pub fn bin_name(mut self, name: impl Into<String>) -> Self {
        self.bin_name = Some(name.into());
        self
    }

    /// Build statically linked `*-unknown-linux-musl` binaries instead of the host Linux target.
    pub fn musl(mut self, enabled: bool) -> Self {
        self.musl = enabled;
        self
    }

    /// Add runtime RPM dependencies (for example `["git"]`).
    pub fn rpm_requires<I, S>(mut self, deps: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.rpm_requires.extend(deps.into_iter().map(Into::into));
        self
    }

    /// Verify that an external tool is installed before running lengthy checks.
    pub fn require_tool<I, S>(mut self, program: impl Into<String>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.required_tools.push(ToolCheck {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
        });
        self
    }

    /// Run an additional check command during deploy/release after Cargo tests succeed.
    pub fn pre_check<I, S>(mut self, program: impl Into<String>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.pre_checks.push(ToolCheck {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
        });
        self
    }

    /// Pass `--features <list>` to `cargo test` and `cargo clippy` checks (useful for feature-gated
    /// fullstack crates such as Dioxus apps with a `server` feature).
    pub fn cargo_features<I, S>(mut self, features: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.cargo_features
            .extend(features.into_iter().map(Into::into));
        self
    }

    /// Enable Docker local build, `ghcr.io` push via `gh auth token`, and optional SSH compose deploy.
    pub fn docker(mut self, docker: DockerConfig) -> Self {
        self.docker = Some(docker);
        self
    }

    /// Package an extra file into the RPM.
    pub fn extra_file(
        mut self,
        source: impl Into<PathBuf>,
        destination: impl Into<String>,
        permissions: u16,
    ) -> Self {
        self.extra_files.push(ExtraFile {
            source: source.into(),
            destination: destination.into(),
            permissions,
        });
        self
    }

    /// Override the repository root directory (auto-detected via git or current directory by default).
    pub fn root(mut self, path: impl Into<PathBuf>) -> Self {
        self.root = Some(path.into());
        self
    }

    pub fn run(self) -> Result<()> {
        let root = match &self.root {
            Some(path) => path.clone(),
            None => detect_repo_root()?,
        };
        env::set_current_dir(&root)
            .with_context(|| format!("Could not enter repository root {}", root.display()))?;

        let args: Vec<_> = env::args().skip(1).collect();
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        match arg_refs.as_slice() {
            ["package"] => {
                let asset = self.build_rpm(&root)?;
                println!("Packaged RPM: {}", asset.display());
                Ok(())
            }
            ["install-rpm"] => {
                let asset = self.build_rpm(&root)?;
                install_rpm(&asset)
            }
            ["deploy", bump @ ("patch" | "minor" | "major")] => self.deploy(&root, bump, false),
            ["deploy", bump @ ("patch" | "minor" | "major"), "--install"] => {
                self.deploy(&root, bump, true)
            }
            ["docker-build"] => self.docker_build(&["latest"]),
            ["docker-push"] => self.docker_push(&["latest"]),
            ["docker-deploy"] => self.docker_deploy(false),
            ["docker-deploy", "--skip-tests"] => self.docker_deploy(true),
            ["docker-release", bump @ ("patch" | "minor" | "major")] => self.docker_release(bump),
            ["help" | "--help" | "-h"] => {
                println!("{USAGE}");
                Ok(())
            }
            _ => bail!("{USAGE}"),
        }
    }

    fn resolve_docker(&self) -> Result<(DockerConfig, String, String)> {
        let docker = self.docker.clone().unwrap_or_default();
        let doc = manifest()?;
        let repo_url = doc["package"]["repository"]
            .as_str()
            .context("Missing package.repository in Cargo.toml")?;
        let image = match &docker.image {
            Some(img) => img.clone(),
            None => ghcr_image_from_repository(repo_url)?,
        };
        let user = match &docker.registry_user {
            Some(u) => u.clone(),
            None => ghcr_owner_from_repository(repo_url)?.to_owned(),
        };
        Ok((docker, image, user))
    }

    fn run_cargo_tests(&self) -> Result<()> {
        let mut args: Vec<String> = vec!["test".into(), "--locked".into()];
        if self.cargo_features.is_empty() {
            args.push("--workspace".into());
        } else {
            args.push("--features".into());
            args.push(self.cargo_features.join(","));
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        run("cargo", &arg_refs)?;

        for check in &self.pre_checks {
            let check_args: Vec<&str> = check.args.iter().map(String::as_str).collect();
            run(&check.program, &check_args)?;
        }
        Ok(())
    }

    fn docker_build(&self, tags: &[&str]) -> Result<()> {
        let (docker, image, _) = self.resolve_docker()?;
        ensure!(
            docker.dockerfile.is_file(),
            "Dockerfile not found at {}",
            docker.dockerfile.display()
        );
        run("docker", &["--version"])?;

        let mut args: Vec<String> = vec![
            "build".into(),
            "-f".into(),
            docker
                .dockerfile
                .to_str()
                .context("Dockerfile path is not UTF-8")?
                .to_owned(),
        ];
        for tag in tags {
            args.push("-t".into());
            args.push(format!("{image}:{tag}"));
        }
        args.push(
            docker
                .context
                .to_str()
                .context("Docker build context is not UTF-8")?
                .to_owned(),
        );
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        run("docker", &arg_refs)?;
        Ok(())
    }

    fn docker_login_ghcr(&self, registry_host: &str, user: &str) -> Result<()> {
        if registry_host == "ghcr.io" {
            let token = output("gh", &["auth", "token"]).context(
                "Could not read GitHub token via `gh auth token`. Run `gh auth login` first.",
            )?;
            println!("+ gh auth token | docker login {registry_host} -u {user} --password-stdin");
            let mut child = Command::new("docker")
                .args(["login", registry_host, "-u", user, "--password-stdin"])
                .stdin(Stdio::piped())
                .spawn()
                .context("Could not run `docker login`")?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(token.as_bytes())?;
            }
            let status = child.wait()?;
            ensure!(
                status.success(),
                "docker login {registry_host} failed ({status}). Ensure your gh token has write:packages (`gh auth refresh -h github.com -s write:packages`)."
            );
        }
        Ok(())
    }

    fn docker_push(&self, tags: &[&str]) -> Result<()> {
        let (docker, image, user) = self.resolve_docker()?;
        self.docker_build(tags)?;
        self.docker_login_ghcr(&docker.registry_host, &user)?;
        for tag in tags {
            let full = format!("{image}:{tag}");
            run("docker", &["push", &full]).with_context(|| {
                format!(
                    "Failed to push {full}. If unauthorized, run: gh auth refresh -h github.com -s write:packages"
                )
            })?;
        }
        Ok(())
    }

    fn remote_compose_deploy(&self, docker: &DockerConfig) -> Result<()> {
        let (Some(host), Some(dir)) = (&docker.remote_host, &docker.remote_dir) else {
            println!("No remote host configured; skipping SSH deployment.");
            return Ok(());
        };

        let mut mkdir_targets = vec![dir.clone()];
        for sub in &docker.remote_dirs {
            mkdir_targets.push(format!("{dir}/{sub}"));
        }
        let mkdir_cmd = format!(
            "mkdir -p {}",
            mkdir_targets
                .iter()
                .map(|p| shell_tilde_path(p))
                .collect::<Vec<_>>()
                .join(" ")
        );
        run("ssh", &[host, &mkdir_cmd])?;

        if let Some(compose) = &docker.compose_file {
            ensure!(
                compose.is_file(),
                "Compose file not found at {}",
                compose.display()
            );
            let compose_str = compose.to_str().context("Compose file path is not UTF-8")?;
            let remote_file = compose
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("docker-compose.yml");
            let dest = format!("{host}:{dir}/{remote_file}");
            run("scp", &[compose_str, &dest])?;
        }

        let dir_path = shell_tilde_path(dir);
        let deploy_cmd = format!(
            "cd {dir_path} && docker compose pull && docker compose up -d && docker compose ps"
        );
        run("ssh", &[host, &deploy_cmd])?;

        if let Some(url) = &docker.remote_health_url {
            let health_cmd = format!(
                "for i in $(seq 1 30); do curl -fsS {url} && echo && exit 0; sleep 0.5; done; echo 'Health check failed for {url}' >&2; exit 1",
                url = shell_quote(url)
            );
            run("ssh", &[host, &health_cmd])?;
        }
        Ok(())
    }

    fn docker_deploy(&self, skip_tests: bool) -> Result<()> {
        for tool in &self.required_tools {
            let args: Vec<&str> = tool.args.iter().map(String::as_str).collect();
            run(&tool.program, &args)?;
        }
        if !skip_tests {
            self.run_cargo_tests()?;
        }
        let (docker, _, _) = self.resolve_docker()?;
        self.docker_push(&["latest"])?;
        self.remote_compose_deploy(&docker)?;
        Ok(())
    }

    fn docker_release(&self, bump: &str) -> Result<()> {
        clean_tree()?;
        let mut doc = manifest()?;
        let version = next_version(package_version(&doc)?, bump)?;
        let tag = format!("v{version}");
        let repository = github_repository(
            doc["package"]["repository"]
                .as_str()
                .context("Missing package.repository")?,
        )?
        .to_owned();
        let origin = output("git", &["remote", "get-url", "--push", "origin"])?;
        ensure!(
            github_repository(&origin)? == repository,
            "origin push URL must match package.repository"
        );
        ensure!(
            !output("git", &["branch", "--show-current"])?.is_empty(),
            "Release requires a checked-out branch, not detached HEAD"
        );
        ensure!(
            output("git", &["tag", "--list", &tag])?.is_empty(),
            "Tag {tag} already exists locally"
        );
        ensure!(
            output(
                "git",
                &["ls-remote", "--tags", "origin", &format!("refs/tags/{tag}")]
            )?
            .is_empty(),
            "Tag {tag} already exists on origin"
        );

        run("gh", &["auth", "status"])?;
        run(
            "gh",
            &["repo", "view", &repository, "--json", "nameWithOwner"],
        )?;
        for tool in &self.required_tools {
            let args: Vec<&str> = tool.args.iter().map(String::as_str).collect();
            run(&tool.program, &args)?;
        }

        println!("Preparing Docker release {tag}; running checks first.");
        self.run_cargo_tests()?;
        clean_tree()?;

        doc["package"]["version"] = value(&version);
        fs::write("Cargo.toml", doc.to_string())?;
        run("cargo", &["update", "--workspace", "--offline"])?;

        let (docker, image, _) = self.resolve_docker()?;
        self.docker_push(&[&tag, "latest"])?;

        run("git", &["add", "--", "Cargo.toml", "Cargo.lock"])?;
        run("git", &["commit", "-m", &format!("Release {tag}")])?;
        clean_tree()?;
        run("git", &["tag", "-a", &tag, "-m", &format!("Release {tag}")])?;
        run(
            "git",
            &[
                "push",
                "--atomic",
                "origin",
                "HEAD",
                &format!("refs/tags/{tag}"),
            ],
        )?;

        run(
            "gh",
            &[
                "release",
                "create",
                &tag,
                "--repo",
                &repository,
                "--verify-tag",
                "--title",
                &tag,
                "--generate-notes",
            ],
        )?;

        println!("Published {tag} and pushed {image}:{tag} + {image}:latest.");
        self.remote_compose_deploy(&docker)?;
        Ok(())
    }

    fn deploy(&self, root: &Path, bump: &str, install_after: bool) -> Result<()> {
        clean_tree()?;
        let mut manifest = manifest()?;
        let version = next_version(package_version(&manifest)?, bump)?;
        let tag = format!("v{version}");
        let repository = github_repository(
            manifest["package"]["repository"]
                .as_str()
                .context("Missing package.repository")?,
        )?
        .to_owned();
        let origin = output("git", &["remote", "get-url", "--push", "origin"])?;
        ensure!(
            github_repository(&origin)? == repository,
            "origin push URL must match package.repository"
        );
        ensure!(
            !output("git", &["branch", "--show-current"])?.is_empty(),
            "Deploy requires a checked-out branch, not detached HEAD"
        );
        ensure!(
            output("git", &["tag", "--list", &tag])?.is_empty(),
            "Tag {tag} already exists locally"
        );
        ensure!(
            output(
                "git",
                &["ls-remote", "--tags", "origin", &format!("refs/tags/{tag}")]
            )?
            .is_empty(),
            "Tag {tag} already exists on origin"
        );

        run("gh", &["auth", "status"])?;
        run(
            "gh",
            &["repo", "view", &repository, "--json", "nameWithOwner"],
        )?;

        for tool in &self.required_tools {
            let args: Vec<&str> = tool.args.iter().map(String::as_str).collect();
            run(&tool.program, &args)?;
        }

        println!("Preparing {tag}; all checks must pass before publishing.");
        run("cargo", &["fmt", "--all", "--", "--check"])?;
        run(
            "cargo",
            &[
                "clippy",
                "--workspace",
                "--all-targets",
                "--locked",
                "--",
                "-D",
                "warnings",
            ],
        )?;
        run("cargo", &["test", "--workspace", "--locked"])?;

        for check in &self.pre_checks {
            let args: Vec<&str> = check.args.iter().map(String::as_str).collect();
            run(&check.program, &args)?;
        }
        clean_tree()?;

        manifest["package"]["version"] = value(&version);
        fs::write("Cargo.toml", manifest.to_string())?;
        // Update only workspace versions; do not upgrade registry dependencies.
        run("cargo", &["update", "--workspace", "--offline"])?;

        let asset = self.build_rpm(root).context(
            "RPM build failed before publishing. The version bump is left uncommitted; fix the build and review Cargo.toml/Cargo.lock before retrying.",
        )?;
        let asset_str = asset.to_str().context("RPM path is not UTF-8")?;

        run("git", &["add", "--", "Cargo.toml", "Cargo.lock"])?;
        run("git", &["commit", "-m", &format!("Release {tag}")])?;
        clean_tree()?;
        run("git", &["tag", "-a", &tag, "-m", &format!("Release {tag}")])?;
        run(
            "git",
            &[
                "push",
                "--atomic",
                "origin",
                "HEAD",
                &format!("refs/tags/{tag}"),
            ],
        )
        .with_context(|| {
            format!(
                "Release commit and tag exist locally. Retry the push with: \
                 git push --atomic origin HEAD refs/tags/{tag}. \
                 Then create the release with: \
                 gh release create {tag} '{asset_str}' --repo {repository} --verify-tag --title {tag} --generate-notes"
            )
        })?;

        run(
            "gh",
            &[
                "release",
                "create",
                &tag,
                asset_str,
                "--repo",
                &repository,
                "--verify-tag",
                "--title",
                &tag,
                "--generate-notes",
            ],
        )
        .with_context(|| {
            format!(
                "Tag was pushed. Check `gh release view {tag} --repo {repository}`. \
                 If no release exists, retry: gh release create {tag} '{asset_str}' --repo {repository} --verify-tag --title {tag} --generate-notes. \
                 If it exists, upload with: gh release upload {tag} '{asset_str}' --repo {repository} --clobber"
            )
        })?;

        println!("Published {tag} with {} attached.", asset.display());
        if install_after {
            install_rpm(&asset)?;
        }
        Ok(())
    }

    fn build_rpm(&self, root: &Path) -> Result<PathBuf> {
        ensure!(env::consts::OS == "linux", "RPM builds require Linux");
        let arch = match env::consts::ARCH {
            "x86_64" => "x86_64",
            "aarch64" => "aarch64",
            arch => bail!("Unsupported RPM architecture: {arch}"),
        };

        let doc = manifest()?;
        let pkg_name = doc["package"]["name"]
            .as_str()
            .context("Missing package.name")?
            .to_owned();
        let bin_name = self.bin_name.as_deref().unwrap_or(&pkg_name);

        let cargo_target = root.join("target");
        let target_dir_str = cargo_target
            .to_str()
            .context("Target directory is not UTF-8")?;

        let binary = if self.musl {
            let triple = format!("{arch}-unknown-linux-musl");
            run(
                "cargo",
                &[
                    "build",
                    "--release",
                    "--locked",
                    "--package",
                    &pkg_name,
                    "--target",
                    &triple,
                    "--target-dir",
                    target_dir_str,
                ],
            )?;
            cargo_target.join(&triple).join("release").join(bin_name)
        } else {
            run(
                "cargo",
                &[
                    "build",
                    "--release",
                    "--locked",
                    "--package",
                    &pkg_name,
                    "--target-dir",
                    target_dir_str,
                ],
            )?;
            cargo_target.join("release").join(bin_name)
        };

        ensure!(
            binary.is_file(),
            "Expected release binary at {}",
            binary.display()
        );

        let output_dir = cargo_target.join("rpm");
        fs::create_dir_all(&output_dir)?;
        let asset = output_dir.join(format!("{pkg_name}.{arch}.rpm"));
        let license = find_license_file(root);

        package_rpm(
            &doc,
            bin_name,
            &binary,
            license.as_deref(),
            arch,
            &self.rpm_requires,
            &self.extra_files,
            &asset,
        )?;
        println!("RPM created: {}", asset.display());
        Ok(asset)
    }
}

pub fn ghcr_image_from_repository(url: &str) -> Result<String> {
    let repo = github_repository(url)?;
    Ok(format!("ghcr.io/{}", repo.to_ascii_lowercase()))
}

pub fn ghcr_owner_from_repository(url: &str) -> Result<&str> {
    let repo = github_repository(url)?;
    let (owner, _name) = repo
        .split_once('/')
        .context("Expected owner/repo in GitHub repository URL")?;
    ensure!(!owner.is_empty(), "Empty owner in GitHub repository URL");
    Ok(owner)
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn shell_tilde_path(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        format!("\"$HOME\"/{}", shell_quote(rest))
    } else if path == "~" {
        "\"$HOME\"".to_string()
    } else {
        shell_quote(path)
    }
}

fn detect_repo_root() -> Result<PathBuf> {
    if let Ok(top) = output("git", &["rev-parse", "--show-toplevel"]) {
        let candidate = PathBuf::from(top);
        if candidate.join("Cargo.toml").is_file() {
            return Ok(candidate);
        }
    }
    let cwd = env::current_dir().context("Could not determine current working directory")?;
    ensure!(
        cwd.join("Cargo.toml").is_file(),
        "Cargo.toml not found in {}",
        cwd.display()
    );
    Ok(cwd)
}

fn find_license_file(root: &Path) -> Option<PathBuf> {
    for candidate in ["LICENSE", "LICENSE-MIT", "LICENSE.md", "LICENSE.txt"] {
        let path = root.join(candidate);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn install_rpm(asset: &Path) -> Result<()> {
    let path = asset.to_str().context("RPM path is not UTF-8")?;
    run("sudo", &["dnf", "install", "-y", path])
}

fn run(program: &str, args: &[&str]) -> Result<()> {
    println!("+ {program} {}", args.join(" "));
    let status = Command::new(program)
        .args(args)
        .status()
        .with_context(|| format!("Could not run {program}; is it installed and on PATH?"))?;
    ensure!(status.success(), "{program} failed: {status}");
    Ok(())
}

fn output(program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program).args(args).output()?;
    ensure!(
        output.status.success(),
        "{program} {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn manifest() -> Result<DocumentMut> {
    fs::read_to_string("Cargo.toml")?
        .parse()
        .context("Invalid Cargo.toml")
}

fn package_version(manifest: &DocumentMut) -> Result<&str> {
    manifest["package"]["version"]
        .as_str()
        .context("Missing package.version")
}

pub fn next_version(current: &str, bump: &str) -> Result<String> {
    let parts = current
        .split('.')
        .map(str::parse::<u64>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let [major, minor, patch] = parts.as_slice() else {
        bail!("Expected a stable major.minor.patch version, got {current}");
    };
    let increment = |n: u64| n.checked_add(1).context("Version component overflow");
    Ok(match bump {
        "major" => format!("{}.0.0", increment(*major)?),
        "minor" => format!("{major}.{}.0", increment(*minor)?),
        "patch" => format!("{major}.{minor}.{}", increment(*patch)?),
        _ => bail!("Unknown version bump: {bump}"),
    })
}

fn clean_tree() -> Result<()> {
    ensure!(
        output("git", &["status", "--porcelain", "--untracked-files=all"])?.is_empty(),
        "Working tree must be clean. Commit or stash changes first."
    );
    Ok(())
}

pub fn github_repository(url: &str) -> Result<&str> {
    let repository = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))
        .context("Expected an HTTPS or SSH github.com repository URL")?;
    Ok(repository.trim_end_matches('/').trim_end_matches(".git"))
}

#[allow(clippy::too_many_arguments)]
pub fn package_rpm(
    manifest: &DocumentMut,
    bin_name: &str,
    binary: &Path,
    license: Option<&Path>,
    arch: &str,
    requires: &[String],
    extra_files: &[ExtraFile],
    destination: &Path,
) -> Result<()> {
    let field = |name: &str| {
        manifest["package"][name]
            .as_str()
            .with_context(|| format!("Missing package.{name}"))
    };
    let pkg_name = field("name")?;
    let mut builder = rpm::PackageBuilder::new(
        pkg_name,
        package_version(manifest)?,
        field("license")?,
        arch,
        field("description")?,
    );
    builder
        .using_config(rpm::BuildConfig::v4().compression(rpm::CompressionType::Gzip))
        .release("1")
        .url(field("repository")?);

    for dep in requires {
        builder.requires(rpm::Dependency::any(dep));
    }

    builder.with_file(
        binary,
        rpm::FileOptions::new(format!("/usr/bin/{bin_name}")).permissions(0o755),
    )?;

    if let Some(license_path) = license {
        let license_name = license_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("LICENSE");
        builder.with_file(
            license_path,
            rpm::FileOptions::new(format!("/usr/share/licenses/{pkg_name}/{license_name}"))
                .permissions(0o644)
                .license(),
        )?;
    }

    for extra in extra_files {
        builder.with_file(
            &extra.source,
            rpm::FileOptions::new(&extra.destination).permissions(extra.permissions),
        )?;
    }

    builder.build()?.write_file(destination)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bumps_increment_and_reset_lower_components() {
        assert_eq!(next_version("1.2.3", "patch").unwrap(), "1.2.4");
        assert_eq!(next_version("1.2.3", "minor").unwrap(), "1.3.0");
        assert_eq!(next_version("1.2.3", "major").unwrap(), "2.0.0");
        assert_eq!(next_version("0.1.0", "major").unwrap(), "1.0.0");
    }

    #[test]
    fn invalid_versions_and_bumps_fail() {
        for version in [
            "1.2",
            "1.2.3.4",
            "1.2.3-rc.1",
            "one.2.3",
            "1.2.18446744073709551615",
        ] {
            assert!(next_version(version, "patch").is_err());
        }
        assert!(next_version("1.2.3", "breaking").is_err());
    }

    #[test]
    fn github_urls_normalize() {
        assert_eq!(
            github_repository("git@github.com:owner/repo.git").unwrap(),
            "owner/repo"
        );
        assert_eq!(
            github_repository("https://github.com/owner/repo").unwrap(),
            "owner/repo"
        );
        assert!(github_repository("https://example.com/owner/repo").is_err());
    }

    #[test]
    fn ghcr_image_and_owner_derive_from_repository() {
        assert_eq!(
            ghcr_image_from_repository("https://github.com/KlevisImeri/onsale").unwrap(),
            "ghcr.io/klevisimeri/onsale"
        );
        assert_eq!(
            ghcr_image_from_repository("git@github.com:KlevisImeri/OnSale.git").unwrap(),
            "ghcr.io/klevisimeri/onsale"
        );
        assert_eq!(
            ghcr_owner_from_repository("https://github.com/KlevisImeri/onsale").unwrap(),
            "KlevisImeri"
        );
    }

    #[test]
    fn shell_helpers_quote_safely() {
        assert_eq!(
            shell_quote("http://127.0.0.1:8084/api/health"),
            "'http://127.0.0.1:8084/api/health'"
        );
        assert_eq!(shell_tilde_path("~/onsale"), "\"$HOME\"/'onsale'");
        assert_eq!(shell_tilde_path("onsale"), "'onsale'");
    }

    #[test]
    fn docker_config_builder_sets_fields() {
        let cfg = DockerConfig::new()
            .image("ghcr.io/klevisimeri/demo")
            .remote("sshkos0", "demo")
            .remote_dirs(["data"])
            .remote_health_url("http://127.0.0.1:8084/api/health");
        assert_eq!(cfg.image.as_deref(), Some("ghcr.io/klevisimeri/demo"));
        assert_eq!(cfg.remote_host.as_deref(), Some("sshkos0"));
        assert_eq!(cfg.remote_dir.as_deref(), Some("demo"));
        assert_eq!(cfg.remote_dirs, vec!["data"]);
        assert_eq!(
            cfg.remote_health_url.as_deref(),
            Some("http://127.0.0.1:8084/api/health")
        );
    }

    #[test]
    fn version_edit_preserves_other_manifest_fields() {
        let source = "[package]\nname = \"example\"\nversion = \"0.1.0\"\n\n# Keep dependencies unchanged\n[dependencies]\nanyhow = \"1\"\n";
        let mut manifest: DocumentMut = source.parse().unwrap();
        let version = next_version(package_version(&manifest).unwrap(), "minor").unwrap();
        manifest["package"]["version"] = value(version);
        assert_eq!(
            manifest.to_string(),
            source.replace("version = \"0.1.0\"", "version = \"0.2.0\"")
        );
    }

    #[test]
    fn rpm_contains_binary_license_and_dependencies() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let binary = directory.path().join("demo");
        let license = directory.path().join("LICENSE");
        let destination = directory.path().join("demo.x86_64.rpm");
        fs::write(&binary, b"test binary")?;
        fs::write(&license, b"MIT license")?;

        let manifest: DocumentMut = r#"
[package]
name = "demo"
version = "0.2.0"
license = "MIT"
description = "Demo CLI"
repository = "https://github.com/KlevisImeri/demo"
"#
        .parse()?;

        package_rpm(
            &manifest,
            "demo",
            &binary,
            Some(&license),
            "x86_64",
            &["git".to_string()],
            &[],
            &destination,
        )?;

        let package = rpm::Package::open(destination)?;
        package.verify_digests()?;
        assert_eq!(package.metadata.get_name()?, "demo");
        assert_eq!(package.metadata.get_version()?, "0.2.0");
        assert_eq!(package.metadata.get_arch()?, "x86_64");
        assert_eq!(package.metadata.get_license()?, "MIT");
        assert!(
            package
                .metadata
                .get_requires()?
                .iter()
                .any(|dep| dep.name == "git")
        );

        let entries = package.metadata.get_file_entries()?;
        assert_eq!(entries.len(), 2);
        for (path, permissions) in [
            ("/usr/bin/demo", 0o755),
            ("/usr/share/licenses/demo/LICENSE", 0o644),
        ] {
            let entry = entries
                .iter()
                .find(|entry| entry.path == Path::new(path))
                .unwrap();
            assert_eq!(entry.mode.permissions(), permissions);
        }
        let files = package
            .files()?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        assert!(files.iter().any(|file| file.content == b"test binary"));
        assert!(files.iter().any(|file| file.content == b"MIT license"));
        Ok(())
    }
}
