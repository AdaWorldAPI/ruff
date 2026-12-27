//! `ruff_python_lower <config.toml>`: compile the slice the config declares.
//! Exits 1 when something the roots reach was not lowered, after writing all
//! output.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context as _, Result, bail};
use ruff_python_lower::config::{BESIDE, Config};
use ruff_python_lower::{compile, emit, overrides, report};

fn main() -> Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [path] = args.as_slice() else {
        bail!("usage: ruff_python_lower <config.toml>");
    };
    let path = Path::new(path);
    let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
    let config: Config = toml::from_str(&text).with_context(|| path.display().to_string())?;
    let base = path.parent().unwrap_or(Path::new("."));

    let root = std::env::var_os(&config.source_env)
        .map(PathBuf::from)
        .with_context(|| format!("set {} to the source checkout", config.source_env))?;
    let git = |args: &[&str]| -> Result<Vec<u8>> {
        let done = Command::new("git")
            .args(["-c", "safe.directory=*", "-C"])
            .arg(&root)
            .args(args)
            .output()?;
        if !done.status.success() {
            bail!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&done.stderr)
            );
        }
        Ok(done.stdout)
    };
    let head = String::from_utf8(git(&["rev-parse", "HEAD"])?)?;
    let head = head.trim();
    if head != config.source_revision {
        bail!(
            "the checkout is at {head}, the config wants {}",
            config.source_revision
        );
    }
    // The files as the commit has them, whatever the working tree holds.
    let read = |p: &str| {
        if let Some(p) = p.strip_prefix(BESIDE) {
            let path = base.join(p);
            return std::fs::read_to_string(&path).with_context(|| path.display().to_string());
        }
        let shown = git(&["show", &format!("{}:./{p}", config.source_revision)])?;
        String::from_utf8(shown).with_context(|| p.to_owned())
    };
    let compiled = compile(&config, &read)?;

    let output = base.join(&config.output);
    std::fs::create_dir_all(&output)?;
    std::fs::write(output.join("lib.rs"), emit::lib_rs(&config, &compiled))?;
    let harvest = base.join(&config.harvest);
    std::fs::create_dir_all(&harvest)?;
    for (name, text) in report::files(&config, &compiled) {
        std::fs::write(harvest.join(name), text)?;
    }

    // Also without `others`, so that no table of an earlier run stays behind.
    let (mut found, mut behind) = (Vec::new(), Vec::new());
    if !config.slice.others.is_empty() {
        let all = [
            "ls-tree",
            "-r",
            "-z",
            "--name-only",
            &config.source_revision,
        ];
        // A path that is no UTF-8 matches no pattern.
        let all = git(&all)?;
        let paths = all.split(|b| *b == 0).filter(|p| !p.is_empty());
        let paths: Vec<String> = paths
            .filter_map(|p| String::from_utf8(p.to_vec()).ok())
            .collect();
        found = overrides::find(&config, &compiled, &paths, &read)?;
        behind = overrides::behind(&config, &compiled, &paths, &read)?;
    }
    let apart = harvest.join(format!("{}.overrides.apart.tsv", config.namespace));
    if !config.slice.apart.is_empty() {
        // A table is enough for whoever asks for what lies there.
        let [(_, table), _] = overrides::files(&config, &behind);
        std::fs::write(apart, table)?;
    } else if apart.exists() {
        // One that an earlier config had.
        std::fs::remove_file(apart)?;
    }
    for (name, text) in overrides::files(&config, &found) {
        std::fs::write(harvest.join(name), text)?;
    }

    let report = report::report(&config, &compiled);
    let mut summary = format!(
        "{} lowered, {} not lowered\n",
        report.lowered, report.not_lowered
    );
    for slag in &report.slag {
        writeln!(summary, "{} {} ({})", slag.count, slag.reason, slag.remedy)?;
        for item in &slag.items {
            writeln!(summary, "  {item}")?;
        }
    }
    std::io::Write::write_all(&mut std::io::stdout(), summary.as_bytes())?;
    Ok(if report.not_lowered == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
