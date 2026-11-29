#![forbid(unsafe_code)]

//! Repository tasks, run as `cargo xtask <task>`.
//!
//! - `ci`: the gate. Format check, layers, clippy with warnings as errors, tests. Stops at the
//!   first failure. Run it before calling work done.
//! - `layers`: checks the crate layering below.

use std::process::{Command, ExitCode};

/// Each workspace crate and its layer. A crate depends only on strictly lower layers; a crate
/// missing from the table is an error, so a new crate has to be placed deliberately.
const LAYERS: &[(&str, u8)] =
    &[("goosesplit-core", 0), ("goosesplit-engine", 1), ("goosesplit-splitdrv", 1), ("goosesplit-winsys", 1), ("goosesplit-ui-egui", 2)];
/// Binaries and tools: they sit on top and may depend on anything.
const EXEMPT: &[&str] = &["goosesplit", "goosesplit-cli", "goosesplit-probe", "xtask"];
/// Window and UI crates, allowed only from this layer up. This keeps the engine usable from the
/// CLI, tests and a web build.
const UI_CRATES: &[&str] = &["egui", "eframe", "winit", "rfd"];
const UI_MIN_LAYER: u8 = 2;

fn main() -> ExitCode {
    let task = std::env::args().nth(1);
    let ok = match task.as_deref() {
        Some("ci") => ci(),
        Some("layers") => report("layers", layers()),
        _ => {
            eprintln!("Usage: cargo xtask <ci|layers>");
            return ExitCode::from(2);
        }
    };
    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn ci() -> bool {
    let steps: [(&str, &dyn Fn() -> bool); 4] = [
        ("fmt", &|| cargo(&["fmt", "--all", "--", "--check"])),
        ("layers", &|| report("layers", layers())),
        ("clippy", &|| cargo(&["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"])),
        ("test", &|| cargo(&["test", "--workspace"])),
    ];
    for (name, step) in steps {
        println!("==> {name}");
        if !step() {
            println!("FAIL {name}");
            return false;
        }
    }
    println!("ok: every step passed");
    true
}

fn cargo(args: &[&str]) -> bool {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    Command::new(cargo).args(args).status().is_ok_and(|status| status.success())
}

fn report(name: &str, result: Result<(), Vec<String>>) -> bool {
    match result {
        Ok(()) => true,
        Err(problems) => {
            for problem in problems {
                eprintln!("{name}: {problem}");
            }
            false
        }
    }
}

fn layer_of(name: &str) -> Option<u8> {
    LAYERS.iter().find(|(krate, _)| *krate == name).map(|(_, layer)| *layer)
}

fn layers() -> Result<(), Vec<String>> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let output = Command::new(cargo).args(["metadata", "--no-deps", "--format-version", "1"]).output().map_err(|error| vec![error.to_string()])?;
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|error| vec![error.to_string()])?;
    let mut problems = Vec::new();
    for package in metadata["packages"].as_array().into_iter().flatten() {
        let name = package["name"].as_str().unwrap_or_default();
        if EXEMPT.contains(&name) {
            continue;
        }
        let Some(layer) = layer_of(name) else {
            problems.push(format!("{name} is not in the LAYERS table (xtask/src/main.rs)"));
            continue;
        };
        for dependency in package["dependencies"].as_array().into_iter().flatten() {
            let dep = dependency["name"].as_str().unwrap_or_default();
            if let Some(dep_layer) = layer_of(dep)
                && dep_layer >= layer
            {
                problems.push(format!("{name} (layer {layer}) depends on {dep} (layer {dep_layer})"));
            }
            let is_ui = UI_CRATES.iter().any(|ui| dep == *ui || dep.starts_with(&format!("{ui}_")) || dep.starts_with(&format!("{ui}-")));
            if is_ui && layer < UI_MIN_LAYER {
                problems.push(format!("{name} (layer {layer}) depends on the UI crate {dep}"));
            }
        }
    }
    if problems.is_empty() { Ok(()) } else { Err(problems) }
}
