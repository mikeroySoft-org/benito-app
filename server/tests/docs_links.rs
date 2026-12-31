use std::{fs, path::Path};

fn relative_links(markdown: &str) -> Vec<&str> {
    let mut links = Vec::new();
    let mut fenced = false;
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let mut rest = line;
        while let Some(start) = rest.find('[') {
            rest = &rest[start + 1..];
            let Some((_, after_label)) = rest.split_once("](") else {
                break;
            };
            let Some((target, after_target)) = after_label.split_once(')') else {
                break;
            };
            rest = after_target;
            if ["http://", "https://", "mailto:", "#"]
                .iter()
                .any(|prefix| target.starts_with(prefix))
            {
                continue;
            }
            let target = target.split(['#', '?']).next().unwrap();
            if !target.is_empty() {
                links.push(target);
            }
        }
    }
    links
}

#[test]
fn relative_doc_links_resolve() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = vec![root.join("README.md"), root.join("server/README.md")];
    for entry in fs::read_dir(root.join("docs")).expect("read docs directory") {
        let path = entry.expect("read docs entry").path();
        if path.is_file() && path.extension().is_some_and(|extension| extension == "md") {
            files.push(path);
        }
    }
    files.sort();
    for file in files {
        let markdown = fs::read_to_string(&file).expect("read documentation");
        for target in relative_links(&markdown) {
            assert!(
                file.parent().unwrap().join(target).exists(),
                "{}: missing link target {target}",
                file.strip_prefix(root).unwrap().display()
            );
        }
    }
}

#[test]
fn link_extractor_finds_relative_links() {
    assert_eq!(
        relative_links("[a](./x.md) [b](../y.md#frag) [c](z.md?query#frag)"),
        ["./x.md", "../y.md", "z.md"]
    );
}

#[test]
fn link_extractor_skips_external_anchor_and_fenced() {
    assert_eq!(
        relative_links(
            "[http](http://example.com) [https](https://example.com) \
             [mail](mailto:parent@example.com) [anchor](#anchor)\n\
             ```markdown\n[hidden](missing.md)\n```\n\
             [visible](real.md)\n   ```\n[also hidden](other.md)\n   ```\n\
             [after](after.md)"
        ),
        ["real.md", "after.md"]
    );
}
