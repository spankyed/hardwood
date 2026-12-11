//! Everything, in one run: what CI runs and nothing else.

use std::path::Path;
use std::process::Command;

use crate::{Outcome, claims, layers, ledger, listed, rows};

/// The crate whose tests a pull request runs apart, once, and only where they can change (`.github/workflows/ci.yml`).
pub const MODELS: &str = "hardwood-models";

/// Whether the models' tests can be left out of a check: only while their crate depends on no other in the
/// workspace, so that nothing outside `crates/models` changes what they compute. A row that gains a dependency
/// refuses the skip, and the workflow's paths that run them have to be widened with it.
pub fn models_stand_alone(layers: &[layers::Layer]) -> Outcome {
    match layers.iter().find(|layer| layer.package == MODELS) {
        Some(layer) if layer.deps.is_empty() && layer.dev.is_empty() => Ok(()),
        Some(layer) => Err(vec![format!(
            "{MODELS} depends on {:?} and {:?}: its tests are no longer left out of a check where crates/models is \
             unchanged, so widen ci.yml's paths for them or drop --except-models",
            layer.deps, layer.dev
        )]),
        None => Err(vec![format!("{MODELS} has no row in xtask/src/layers.rs")]),
    }
}

/// Run every part, each to its end, and say which failed. With `except_models`, the models' tests are left out,
/// and only while [`models_stand_alone`] holds.
pub fn all(root: &Path, except_models: bool) -> Outcome {
    if except_models {
        models_stand_alone(layers::LAYERS)?;
    }
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let run = |args: &[&str], env: &[(&str, &str)]| -> Outcome {
        let status = Command::new(&cargo).args(args).envs(env.iter().copied()).current_dir(root).status();
        match status {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(vec![format!("`cargo {}` failed: {status}", args.join(" "))]),
            Err(error) => Err(vec![format!("`cargo {}` did not start: {error}", args.join(" "))]),
        }
    };

    type Part<'a> = (&'static str, Box<dyn Fn() -> Outcome + 'a>);
    let parts: [Part; 8] = [
        ("layers", Box::new(|| layers::check(root, layers::LAYERS))),
        ("claims", Box::new(|| ledger::check(root, &claims::LEDGER))),
        ("rows", Box::new(|| rows::check(root))),
        ("listed", Box::new(|| listed::check(root))),
        ("format", Box::new(|| run(&["fmt", "--all", "--check"], &[]))),
        ("lints", Box::new(|| run(&["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"], &[]))),
        (
            "tests",
            Box::new(|| match except_models {
                false => run(&["test", "--workspace"], &[]),
                true => run(&["test", "--workspace", "--exclude", MODELS], &[]),
            }),
        ),
        ("docs", Box::new(|| run(&["doc", "--workspace", "--no-deps"], &[("RUSTDOCFLAGS", "-D warnings")]))),
    ];

    let mut failed = Vec::new();
    for (name, part) in parts {
        eprintln!("--- {name}");
        if let Err(problems) = part() {
            for problem in &problems {
                eprintln!("{problem}");
            }
            failed.push(name);
        }
    }
    if failed.is_empty() {
        eprintln!("--- all of it holds");
        Ok(())
    } else {
        Err(vec![format!("--- failed: {}", failed.join(", "))])
    }
}

#[cfg(test)]
mod tests {
    use super::{MODELS, models_stand_alone};
    use crate::layers::{LAYERS, Layer, Sees};

    fn models(deps: &'static [&'static str], dev: &'static [&'static str]) -> Layer {
        Layer { dir: "crates/models", package: MODELS, sees: Sees::Std, unsafe_code: false, deps, dev }
    }

    #[test]
    fn the_models_stand_alone_in_the_table_as_it_is() {
        assert_eq!(models_stand_alone(LAYERS), Ok(()));
    }

    #[test]
    fn a_models_row_with_a_dependency_or_none_at_all_refuses_the_skip() {
        assert!(models_stand_alone(&[models(&["hardwood-format"], &[])]).is_err());
        assert!(models_stand_alone(&[models(&[], &["hardwood-sim"])]).is_err());
        assert!(models_stand_alone(&[]).is_err());
        assert_eq!(models_stand_alone(&[models(&[], &[])]), Ok(()));
    }
}
