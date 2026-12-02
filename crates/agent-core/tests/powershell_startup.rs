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

fn time(label: &str, base: &Path, inherit_all: bool, extra: bool, appdata: bool) -> String {
    let dir = base.join(label);
    let (home, tmp) = (dir.join("home"), dir.join("tmp"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    if appdata {
        std::fs::create_dir_all(home.join(r"AppData\Local")).unwrap();
        std::fs::create_dir_all(home.join(r"AppData\Roaming")).unwrap();
    }
    let launch = shell_launch(
        "Write-Output ok",
        &ShellDirs {
            cwd: dir.clone(),
            home: home.clone(),
            tmp,
        },
        |n| std::env::var_os(n),
    );
    let mut runs = Vec::new();
    for _ in 0..4 {
        let mut cmd = Command::new(&launch.program);
        cmd.args(&launch.args)
            .current_dir(&launch.cwd)
            .stdin(Stdio::null());
        if !inherit_all {
            cmd.env_clear().envs(&launch.env);
            if extra {
                for name in EXTRA {
                    if let Some(v) = std::env::var_os(name) {
                        cmd.env(OsString::from(name), v);
                    }
                }
            }
        }
        let started = Instant::now();
        let out = cmd.output().unwrap();
        runs.push(format!(
            "{:.2}s{}",
            started.elapsed().as_secs_f64(),
            if out.status.success() {
                ""
            } else {
                " (failed)"
            }
        ));
    }
    let cache = std::fs::read_dir(home.join(r"AppData\Local\Microsoft\Windows\PowerShell"))
        .map(|d| d.count())
        .unwrap_or(0);
    format!(
        "{label:<28} {} | cache entries afterwards: {cache}",
        runs.join("  ")
    )
}

#[test]
fn measure_powershell_startup() {
    let base = std::env::temp_dir().join(format!("og-ps-{}", std::process::id()));
    let mut lines = vec![
        time("allowlist (as shipped)", &base, false, false, false),
        time("allowlist + AppData dirs", &base, false, false, true),
        time("allowlist + system vars", &base, false, true, false),
        time("allowlist + both", &base, false, true, true),
        time("full app environment", &base, true, false, false),
    ];
    lines.insert(
        0,
        String::from("PowerShell launch times (4 sequential runs each):"),
    );
    let _ = std::fs::remove_dir_all(&base);
    panic!("\n{}\n", lines.join("\n"));
}
