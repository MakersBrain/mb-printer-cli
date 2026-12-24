// SPDX-License-Identifier: AGPL-3.0-or-later
use std::{fs, path::Path, process::Command};

/// A release layout in `layout`: the CLI manifest, changelog and lock file in
/// `mb-printer-cli/`, and the printer SDK's `VERSION` beside it in
/// `mb-printer-sdk/`, as CI and the release check them out. The printer
/// crates' path dependencies pin `dependency` (the printer SDK version they
/// should follow); `sdk` is written to the SDK's `VERSION`, or no `VERSION`
/// at all for `None`.
struct Release<'a> {
    version: &'a str,
    dependency: &'a str,
    sdk: Option<&'a str>,
    changelog: &'a str,
    locked: &'a str,
}

const READY: &str = "# Changelog\n\n## Unreleased\n\nNo changes yet.\n\n## 0.1.0\n\n- Ready.\n";

impl Release<'_> {
    fn write(&self, layout: &Path) -> std::path::PathBuf {
        let root = layout.join("mb-printer-cli");
        let sdk = layout.join("mb-printer-sdk");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&sdk).unwrap();
        let (version, dependency) = (self.version, self.dependency);
        fs::write(
            root.join("Cargo.toml"),
            format!(
                "[package]\nname = \"mb-printer-cli\"\nversion = \"{version}\"\n\
                 [dependencies]\nmb-printer-core = {{ version = \"{dependency}\", path = \"../mb-printer-sdk/crates/mb-printer-core\" }}\n\
                 mb-printer-native = {{ version = \"{dependency}\", path = \"../mb-printer-sdk/crates/mb-printer-native\" }}\n"
            ),
        )
        .unwrap();
        fs::write(root.join("CHANGELOG.md"), self.changelog).unwrap();
        fs::write(
            root.join("Cargo.lock"),
            format!(
                "[[package]]\nname = \"mb-printer-cli\"\nversion = \"{}\"\n",
                self.locked
            ),
        )
        .unwrap();
        let version_file = sdk.join("VERSION");
        match self.sdk {
            Some(sdk_version) => fs::write(&version_file, format!("{sdk_version}\n")).unwrap(),
            None => {
                let _ = fs::remove_file(&version_file);
            }
        }
        root
    }
}

fn gate(root: &Path, tag: &str) -> bool {
    Command::new("sh")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/scripts/check_release_version.sh"
        ))
        .arg(tag)
        .env("RELEASE_ROOT", root)
        .status()
        .unwrap()
        .success()
}

/// Runs the gate, expects it to refuse and returns what it wrote to stderr.
fn refusal(root: &Path, tag: &str) -> String {
    let output = Command::new("sh")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/scripts/check_release_version.sh"
        ))
        .arg(tag)
        .env("RELEASE_ROOT", root)
        .output()
        .unwrap();
    assert!(!output.status.success(), "the gate accepted {tag}");
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn release_gate_accepts_only_consistent_finalized_version() {
    let directory = tempfile::tempdir().unwrap();
    let consistent = Release {
        version: "0.1.0",
        dependency: "0.2.0",
        sdk: Some("0.2.0"),
        changelog: READY,
        locked: "0.1.0",
    };
    let root = consistent.write(directory.path());
    assert!(gate(&root, "v0.1.0"));
    assert!(!gate(&root, "v0.1.1"));

    Release {
        changelog: "# Changelog\n\n## Unreleased\n\n- Not finalized.\n\n## 0.1.0\n\n- Ready.\n",
        ..consistent
    }
    .write(directory.path());
    assert!(!gate(&root, "v0.1.0"));
    // Between releases, CI checks the manifest only and accepts pending entries.
    assert!(gate(&root, "--manifest-only"));

    Release {
        locked: "0.0.9",
        ..consistent
    }
    .write(directory.path());
    assert!(!gate(&root, "v0.1.0"));
}

/// The printer crates follow the printer SDK's `VERSION`, not the CLI's own
/// version (story E2-23).
#[test]
fn release_gate_checks_printer_crates_against_the_printer_sdk_version() {
    let directory = tempfile::tempdir().unwrap();
    let consistent = Release {
        version: "0.1.0",
        dependency: "0.2.0",
        sdk: Some("0.2.0"),
        changelog: READY,
        locked: "0.1.0",
    };
    let root = consistent.write(directory.path());
    assert!(gate(&root, "--manifest-only"));

    // Pinning the CLI's own version, as before E2-23, is refused.
    Release {
        dependency: "0.1.0",
        ..consistent
    }
    .write(directory.path());
    let pinned = "mb-printer-core path dependency must pin the printer SDK version 0.2.0";
    assert!(refusal(&root, "--manifest-only").contains(pinned));
    assert!(refusal(&root, "v0.1.0").contains(pinned));

    // The dots of the version match dots only.
    Release {
        dependency: "0x2x0",
        ..consistent
    }
    .write(directory.path());
    assert!(refusal(&root, "--manifest-only").contains(pinned));

    // An SDK checkout of another version is refused.
    Release {
        sdk: Some("0.3.0"),
        ..consistent
    }
    .write(directory.path());
    assert!(
        refusal(&root, "--manifest-only")
            .contains("mb-printer-core path dependency must pin the printer SDK version 0.3.0")
    );

    // So are a missing and a malformed SDK VERSION.
    Release {
        sdk: None,
        ..consistent
    }
    .write(directory.path());
    let missing = refusal(&root, "--manifest-only");
    assert!(missing.contains("missing "), "{missing}");
    assert!(missing.contains("mb-printer-sdk/VERSION"), "{missing}");
    Release {
        sdk: Some("0.2"),
        dependency: "0.2",
        ..consistent
    }
    .write(directory.path());
    assert!(
        refusal(&root, "--manifest-only")
            .contains("printer SDK version must be MAJOR.MINOR.PATCH: 0.2")
    );
}

/// The SDKs the CLI pins, by the name used in `.github/<name>-sdk-ref`,
/// `scripts/check_sdk_pin.sh <name>` and the repository `mb-<name>-sdk`.
const SDKS: [&str; 2] = ["printer", "studio"];
const WORKFLOWS: [&str; 2] = [".github/workflows/ci.yml", ".github/workflows/release.yml"];

fn check_pin(root: &Path, release_root: Option<&Path>, name: &str) -> std::process::Output {
    let mut command = Command::new("sh");
    command
        .arg(root.join("scripts/check_sdk_pin.sh"))
        .arg(name)
        .arg(root.join(format!("../mb-{name}-sdk")));
    if let Some(release_root) = release_root {
        command.env("RELEASE_ROOT", release_root);
    }
    command.output().unwrap()
}

fn run_text(step: &serde_yaml::Value) -> &str {
    step["run"].as_str().unwrap_or_default()
}

/// Whether some job of `workflow` reads `.github/<name>-sdk-ref`, checks out
/// `mb-<name>-sdk` at that pin with its full history, checks that the
/// checkout is the pin and that the pin is on the SDK's `main`, and links or
/// copies the checkout to `../mb-<name>-sdk`.
fn workflow_checks_out_pin(workflow: &serde_yaml::Value, name: &str) -> bool {
    let Some(jobs) = workflow["jobs"].as_mapping() else {
        return false;
    };
    let read = format!("{name}=$(tr -d '[:space:]' < .github/{name}-sdk-ref)");
    let pin = format!("${{{{ steps.pins.outputs.{name} }}}}");
    let repository = format!("makersbrain/mb-{name}-sdk");
    let sibling = format!("../mb-{name}-sdk");
    jobs.values().any(|job| {
        let Some(steps) = job["steps"].as_sequence() else {
            return false;
        };
        let reads_pin = steps
            .iter()
            .any(|step| step["id"].as_str() == Some("pins") && run_text(step).contains(&read));
        let checkout = steps.iter().find(|step| {
            step["uses"]
                .as_str()
                .is_some_and(|uses| uses.starts_with("actions/checkout@"))
                && step["with"]["repository"]
                    .as_str()
                    .is_some_and(|repo| repo.eq_ignore_ascii_case(&repository))
                && step["with"]["ref"].as_str() == Some(pin.as_str())
                && step["with"]["fetch-depth"].as_u64() == Some(0)
        });
        let Some(path) = checkout.and_then(|step| step["with"]["path"].as_str()) else {
            return false;
        };
        let verified = steps.iter().any(|step| {
            let run = run_text(step);
            run.contains(&format!("git -C {path} rev-parse HEAD"))
                && run.contains(&pin)
                && run.contains(&format!("scripts/check_sdk_pin.sh {name} {path}"))
        });
        let placed = steps.iter().any(|step| {
            let run = run_text(step);
            (run.contains("ln -s") || run.contains("cp -R"))
                && run.contains(path)
                && run.contains(&sibling)
        });
        reads_pin && verified && placed
    })
}

#[test]
fn sdk_pins_are_reachable_main_commits() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for name in SDKS {
        let pin = fs::read_to_string(root.join(format!(".github/{name}-sdk-ref"))).unwrap();
        let pin = pin.trim();
        assert_eq!(pin.len(), 40, "{name} pin");
        assert!(
            pin.bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
            "{name} pin"
        );

        let checked = check_pin(root, None, name);
        assert!(
            checked.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&checked.stderr)
        );
        assert_eq!(String::from_utf8(checked.stdout).unwrap().trim(), pin);
    }
}

#[test]
fn sdk_pin_check_rejects_a_malformed_or_missing_pin() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for name in SDKS {
        // Malformed forms of this SDK's own pin, so they fail on their format
        // and not because the commit is missing from the checkout.
        let pin = fs::read_to_string(root.join(format!(".github/{name}-sdk-ref"))).unwrap();
        let pin = pin.trim();
        let release = tempfile::tempdir().unwrap();
        fs::create_dir(release.path().join(".github")).unwrap();
        let file = release.path().join(format!(".github/{name}-sdk-ref"));
        let format_error =
            format!(".github/{name}-sdk-ref must contain exactly one full lowercase commit SHA");
        for malformed in [
            "not-a-commit".to_owned(),
            pin.to_uppercase(),
            pin[..7].to_owned(),
            format!("{pin}0"),
        ] {
            fs::write(&file, format!("{malformed}\n")).unwrap();
            let rejected = check_pin(root, Some(release.path()), name);
            assert!(
                !rejected.status.success(),
                "{name} pin {malformed:?} was accepted"
            );
            let stderr = String::from_utf8_lossy(&rejected.stderr);
            assert!(
                stderr.contains(&format_error),
                "{name} pin {malformed:?}: {stderr}"
            );
        }

        fs::remove_file(&file).unwrap();
        let missing = check_pin(root, Some(release.path()), name);
        assert!(!missing.status.success());
        let stderr = String::from_utf8_lossy(&missing.stderr);
        assert!(
            stderr.contains(&format!(".github/{name}-sdk-ref is missing")),
            "{name}: {stderr}"
        );

        // A directory that is not a checkout gets the clone instructions.
        let not_checkout = tempfile::tempdir().unwrap();
        let unchecked = Command::new("sh")
            .arg(root.join("scripts/check_sdk_pin.sh"))
            .arg(name)
            .arg(not_checkout.path())
            .output()
            .unwrap();
        assert!(!unchecked.status.success());
        let stderr = String::from_utf8_lossy(&unchecked.stderr);
        assert!(
            stderr.contains(&format!(
                "clone https://github.com/MakersBrain/mb-{name}-sdk beside the CLI as ../mb-{name}-sdk"
            )),
            "{name}: {stderr}"
        );
    }

    // An SDK name is required, so the old `check_sdk_pin.sh <checkout>` fails.
    let unknown = Command::new("sh")
        .arg(root.join("scripts/check_sdk_pin.sh"))
        .arg("../mb-printer-sdk")
        .output()
        .unwrap();
    assert_eq!(unknown.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&unknown.stderr).starts_with("usage: check_sdk_pin.sh"));
}

#[test]
fn every_build_path_checks_out_both_sdks_at_their_pins() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for workflow in WORKFLOWS {
        let contents = fs::read_to_string(root.join(workflow)).unwrap();
        let workflow_yaml = serde_yaml::from_str::<serde_yaml::Value>(&contents).unwrap();
        for name in SDKS {
            assert!(
                workflow_checks_out_pin(&workflow_yaml, name),
                "{workflow} does not check out mb-{name}-sdk at .github/{name}-sdk-ref"
            );
        }
        for name in SDKS {
            // Without that SDK's checkout step, the same workflow fails the check.
            let mut without = workflow_yaml.clone();
            let repository = format!("makersbrain/mb-{name}-sdk");
            for job in without["jobs"].as_mapping_mut().unwrap().values_mut() {
                if let Some(steps) = job["steps"].as_sequence_mut() {
                    steps.retain(|step| {
                        !step["with"]["repository"]
                            .as_str()
                            .is_some_and(|repo| repo.eq_ignore_ascii_case(&repository))
                    });
                }
            }
            assert!(!workflow_checks_out_pin(&without, name));
            for other in SDKS.into_iter().filter(|other| *other != name) {
                assert!(workflow_checks_out_pin(&without, other));
            }
        }
    }

    let candidate = fs::read_to_string(root.join("scripts/build_release_candidate.sh")).unwrap();
    assert!(candidate.contains("scripts/check_sdk_pin.sh\" printer \"$sdk_root\""));
    assert!(candidate.contains("git -C \"$sdk_root\" archive \"$sdk_ref\""));
    assert!(candidate.contains("scripts/check_sdk_pin.sh\" studio \"$studio_sdk_root\""));
    assert!(candidate.contains("git -C \"$studio_sdk_root\" archive \"$studio_sdk_ref\""));
}
