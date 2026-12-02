//! TEMPORARY (PR #110): measures how long a PowerShell launch takes under different
//! environments, then fails on purpose so CI prints the numbers. Removed once measured.
#![cfg(windows)]

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

use agent_core::sandbox::{shell_launch, ShellDirs};

const EXTRA: &[&str] = &[
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "ProgramData",
    "ALLUSERSPROFILE",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "CommonProgramW6432",
    "PSModulePath",
    "USERNAME",
    "USERDOMAIN",
    "COMPUTERNAME",
];

/// One launch with the shipped allow-list plus `add`; the elapsed seconds.
fn once(base: &Path, add: &[&str]) -> f64 {
    let dir = base.join(format!("{}", add.len()));
    let (home, tmp) = (dir.join("home"), dir.join("tmp"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    let launch = shell_launch(
        "Write-Output ok",
        &ShellDirs {
            cwd: dir.clone(),
            home,
            tmp,
        },
        |n| std::env::var_os(n),
    );
    let mut cmd = Command::new(&launch.program);
    cmd.args(&launch.args)
        .current_dir(&launch.cwd)
        .stdin(Stdio::null())
        .env_clear()
        .envs(&launch.env);
    for name in add {
        if let Some(v) = std::env::var_os(name) {
            cmd.env(OsString::from(name), v);
        }
    }
    let started = Instant::now();
    cmd.output().unwrap();
    started.elapsed().as_secs_f64()
}

#[test]
fn measure_powershell_startup() {
    let base = std::env::temp_dir().join(format!("og-ps-{}", std::process::id()));
    let mut lines = vec![String::from("PowerShell launch, allow-list plus:")];
    lines.push(format!("{:<26} {:.2}s", "(nothing)", once(&base, &[])));
    lines.push(format!("{:<26} {:.2}s", "(all)", once(&base, EXTRA)));
    for name in EXTRA {
        lines.push(format!("only {name:<21} {:.2}s", once(&base, &[name])));
    }
    for name in EXTRA {
        let rest: Vec<&str> = EXTRA.iter().copied().filter(|n| n != name).collect();
        lines.push(format!("all but {name:<18} {:.2}s", once(&base, &rest)));
    }
    let present: Vec<String> = EXTRA
        .iter()
        .map(|n| format!("{n}={}", std::env::var_os(n).is_some()))
        .collect();
    lines.push(format!("set in CI: {}", present.join(" ")));
    let _ = std::fs::remove_dir_all(&base);
    panic!("\n{}\n", lines.join("\n"));
}
