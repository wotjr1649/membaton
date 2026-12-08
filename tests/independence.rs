//! Independence (overview constraints): the product source names no other product and the spikes and scripts
//! read no other product's folder. Documents and test data may name them; hosts and API vendors are not other products.
use std::path::{Path, PathBuf};

const OTHER_PRODUCTS: [&str; 6] = ["claude-mem", "claude_mem", "devflow", "tokeneconomizer", "engram", "openrouter"];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if !matches!(p.file_name().and_then(|n| n.to_str()), Some("__pycache__" | "target" | ".git")) {
                files(&p, out);
            }
        } else {
            out.push(p);
        }
    }
}

/// The text files under `dirs` (binary files, which are not UTF-8, are skipped).
fn texts(dirs: &[&str]) -> Vec<(PathBuf, String)> {
    let mut all = Vec::new();
    for d in dirs {
        files(&root().join(d), &mut all);
    }
    all.into_iter().filter_map(|p| std::fs::read_to_string(&p).ok().map(|t| (p, t))).collect()
}

#[test]
fn the_product_source_names_no_other_product() {
    let mut found = Vec::new();
    let mut check = |p: &Path, t: &str| {
        let lower = t.to_lowercase();
        found.extend(OTHER_PRODUCTS.iter().filter(|w| lower.contains(*w)).map(|w| format!("{} names {w}", p.display())));
    };
    for (p, t) in texts(&["src", "plugin", "examples"]) {
        check(&p, &t);
    }
    let manifest = root().join("Cargo.toml");
    check(&manifest, &std::fs::read_to_string(&manifest).unwrap());
    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn spikes_and_scripts_read_no_other_products_folder() {
    let found: Vec<String> = texts(&["spikes", "scripts"])
        .into_iter()
        .filter(|(_, t)| t.to_lowercase().contains(".claude-mem"))
        .map(|(p, _)| p.display().to_string())
        .collect();
    assert!(found.is_empty(), "{found:#?}");
}
