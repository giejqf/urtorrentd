// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 urtorrentd contributors

//! `cargo xtask <command>`: developer commands (AGENTS.md section 7).
//!
//! - `check`: fmt, clippy `-D warnings`, tests, docs, cargo-deny
//! - `openapi`: regenerate `openapi.json` from the code
//! - `sdk`: generate TypeScript types from `openapi.json` and type-check a client
//! - `web`: the web UI's checks and end-to-end tests (`frontend/AGENTS.md` 9)
//! - `dist`: a release binary with the web UI built in (ADR 0008)
//! - `badges`: regenerate the README's badges (`docs/badges`)

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn run(cmd: &mut Command, what: &str) -> Result<()> {
    eprintln!("==> {what}");
    let status = cmd
        .current_dir(root())
        .status()
        .with_context(|| format!("running {what}"))?;
    if !status.success() {
        bail!("{what} failed ({status})");
    }
    Ok(())
}

/// Like [`run`], in `dir` instead of the repository root.
fn run_in(dir: &Path, cmd: &mut Command, what: &str) -> Result<()> {
    eprintln!("==> {what}");
    let status = cmd
        .current_dir(dir)
        .status()
        .with_context(|| format!("running {what}"))?;
    if !status.success() {
        bail!("{what} failed ({status})");
    }
    Ok(())
}

fn cargo() -> Command {
    Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
}

fn have(tool: &str, arg: &str) -> bool {
    Command::new(tool)
        .arg(arg)
        .output()
        .is_ok_and(|o| o.status.success())
}

fn check() -> Result<()> {
    run(
        cargo().args(["fmt", "--all", "--check"]),
        "cargo fmt --check",
    )?;
    run(
        cargo().args([
            "clippy",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ]),
        "cargo clippy",
    )?;
    run(cargo().args(["test", "--workspace"]), "cargo test")?;
    run(
        cargo()
            .args(["doc", "--workspace", "--no-deps"])
            .env("RUSTDOCFLAGS", "-D warnings"),
        "cargo doc",
    )?;
    if cargo()
        .args(["deny", "--version"])
        .output()
        .is_ok_and(|o| o.status.success())
    {
        run(cargo().args(["deny", "check"]), "cargo deny check")?;
    } else {
        eprintln!("==> cargo deny: not installed, skipped (CI runs it)");
    }
    Ok(())
}

fn openapi() -> Result<()> {
    let out = cargo()
        .args(["run", "-q", "-p", "urtorrentd", "--", "openapi"])
        .current_dir(root())
        .output()
        .context("running urtorrentd openapi")?;
    if !out.status.success() {
        bail!(
            "urtorrentd openapi failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    std::fs::write(root().join("openapi.json"), &out.stdout).context("writing openapi.json")?;
    eprintln!("==> wrote openapi.json ({} bytes)", out.stdout.len());
    Ok(())
}

fn sdk() -> Result<()> {
    if !have("npm", "--version") {
        bail!("npm is required for `xtask sdk` (Node.js 20+)");
    }
    let dir = root().join("sdk/typescript");
    npm_ready(&dir)?;
    eprintln!("==> npm run check (sdk/typescript)");
    let status = Command::new("npm")
        .args(["run", "-s", "check"])
        .current_dir(&dir)
        .status()
        .context("running npm")?;
    if !status.success() {
        bail!("the TypeScript SDK check failed");
    }
    Ok(())
}

/// `npm ci` in `dir` unless its dependencies are installed and up to date
/// with `package-lock.json`.
fn npm_ready(dir: &Path) -> Result<()> {
    let lock = dir.join("package-lock.json");
    let installed = dir.join("node_modules/.package-lock.json");
    let fresh = match (std::fs::metadata(&lock), std::fs::metadata(&installed)) {
        (Ok(l), Ok(i)) => match (l.modified(), i.modified()) {
            (Ok(lt), Ok(it)) => it >= lt,
            _ => false,
        },
        (Err(_), _) => dir.join("node_modules").exists(),
        _ => false,
    };
    if fresh {
        return Ok(());
    }
    run_in(
        dir,
        Command::new("npm").args(["ci", "--no-audit", "--no-fund"]),
        "npm ci",
    )
}

/// The web UI: `npm run check` (types, lint, format, unit tests, build),
/// then the end-to-end tests against real daemons (`npm run e2e` builds the
/// daemon first; Playwright's Chromium must be installed).
fn web() -> Result<()> {
    if !have("npm", "--version") {
        bail!("npm is required for `xtask web` (Node.js 22)");
    }
    let dir = root().join("frontend");
    npm_ready(&dir)?;
    run_in(
        &dir,
        Command::new("npm").args(["run", "-s", "check"]),
        "npm run check (frontend)",
    )?;
    run_in(
        &dir,
        Command::new("npm").args(["run", "-s", "e2e"]),
        "npm run e2e (frontend)",
    )
}

/// A release binary with the web UI built in: build the UI, then the
/// daemon with the `web-ui` feature, which embeds `frontend/dist`.
fn dist() -> Result<()> {
    if !have("npm", "--version") {
        bail!("npm is required for `xtask dist` (Node.js 22)");
    }
    let dir = root().join("frontend");
    npm_ready(&dir)?;
    run_in(
        &dir,
        Command::new("npm").args(["run", "-s", "build"]),
        "npm run build (frontend)",
    )?;
    run(
        cargo().args([
            "build",
            "--release",
            "-p",
            "urtorrentd",
            "--features",
            "web-ui",
        ]),
        "cargo build --release --features web-ui",
    )?;
    eprintln!("==> target/release/urtorrentd serves the web UI at /");
    Ok(())
}

/// The README's badges: badge-maker turns what the repository says (version,
/// toolchain, library, schema, coverage tables) into `docs/badges/*.svg`.
fn badges() -> Result<()> {
    if !have("npm", "--version") {
        bail!("npm is required for `xtask badges` (Node.js 20+)");
    }
    let dir = root().join("docs/badges");
    npm_ready(&dir)?;
    run_in(
        &dir,
        Command::new("npm").args(["run", "-s", "generate"]),
        "npm run generate (docs/badges)",
    )
}

fn main() -> ExitCode {
    let cmd = std::env::args().nth(1).unwrap_or_default();
    let r = match cmd.as_str() {
        "check" => check(),
        "openapi" => openapi(),
        "sdk" => sdk(),
        "web" => web(),
        "dist" => dist(),
        "badges" => badges(),
        _ => {
            eprintln!("usage: cargo xtask <check|openapi|sdk|web|dist|badges>");
            return ExitCode::FAILURE;
        }
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
