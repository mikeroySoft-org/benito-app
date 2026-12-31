use std::{collections::BTreeSet, fs, path::Path};

fn extract_script_refs(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && !"-_./:".contains(c))
        .filter_map(|token| {
            let token = token.trim_end_matches(['.', ':']);
            let path = token.strip_prefix("./").unwrap_or(token);
            let filename = path.strip_prefix("scripts/")?;
            let stem = filename
                .strip_suffix(".sh")
                .or_else(|| filename.strip_suffix(".py"))?;
            (!stem.is_empty()
                && stem
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)))
            .then(|| path.to_owned())
        })
        .collect()
}

fn doc_script_refs() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = vec![
        root.join("README.md"),
        root.join("CONTRIBUTING.md"),
        root.join("server/README.md"),
    ];
    for entry in fs::read_dir(root.join("docs")).expect("read docs directory") {
        let path = entry.expect("read docs entry").path();
        if path.is_file() && path.extension().is_some_and(|extension| extension == "md") {
            files.push(path);
        }
    }
    files.sort();
    let mut refs = Vec::new();
    for file in files {
        let markdown = fs::read_to_string(&file).expect("read documentation");
        let doc = file.strip_prefix(root).unwrap().display().to_string();
        for script in extract_script_refs(&markdown) {
            refs.push((doc.clone(), script));
        }
    }
    refs
}

#[test]
fn extract_script_refs_finds_paths_and_ignores_urls() {
    assert_eq!(
        extract_script_refs(
            "`scripts/back-up.sh`\n```sh\n./scripts/check_2.py\n```\n\
             Run scripts/plain.v1.sh. scripts/back-up.sh scripts/\n\
             https://example.com/scripts/x.sh [url](http://example.com/scripts/y.py)\n\
             scripts/no.txt scripts/.sh scripts/nested/x.sh"
        ),
        [
            "scripts/back-up.sh",
            "scripts/check_2.py",
            "scripts/plain.v1.sh",
            "scripts/back-up.sh",
        ]
    );
}

#[test]
fn every_script_named_in_docs_exists() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for (doc, script) in doc_script_refs() {
        assert!(
            root.join(&script).is_file(),
            "{doc}: missing script {script}"
        );
    }
}

#[test]
fn doc_script_scan_is_not_empty() {
    let scripts: BTreeSet<_> = doc_script_refs()
        .into_iter()
        .map(|(_, script)| script)
        .collect();
    assert!(
        scripts.len() >= 3,
        "expected at least 3 distinct script references, found {scripts:?}"
    );
}

#[cfg(unix)]
#[test]
fn referenced_shell_scripts_are_executable() {
    use std::os::unix::fs::PermissionsExt;

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for (doc, script) in doc_script_refs() {
        let path = root.join(&script);
        if script.ends_with(".sh") && path.is_file() {
            let mode = fs::metadata(&path)
                .expect("read script metadata")
                .permissions()
                .mode();
            assert_ne!(mode & 0o111, 0, "{doc}: script {script} is not executable");
        }
    }
}
