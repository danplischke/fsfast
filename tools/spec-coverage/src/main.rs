//! `spec-coverage`: the specification-coverage gate (CLAUDE.md,
//! "Specification coverage"). Run from the repository root:
//! `cargo run -q -p spec-coverage` (or with the root as the one argument).

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

use spec_coverage::{Input, check, render};

/// Directories searched for `spec:` tags.
const SOURCE_DIRS: [&str; 4] = ["crates", "python", "tests", "tools"];

fn main() -> ExitCode {
    let root = std::env::args().nth(1).unwrap_or_else(|| ".".to_owned());
    let root = Path::new(&root);
    let input = match load(root) {
        Ok(input) => input,
        Err(error) => {
            eprintln!("spec-coverage: {error}");
            return ExitCode::from(2);
        }
    };
    let report = check(&input);
    print!("{}", render(&report));
    if report.findings.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn load(root: &Path) -> Result<Input, String> {
    let dir = root.join("spec-coverage");
    let read = |p: &Path| std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()));
    let documents = read(&dir.join("documents.tsv"))?;
    let mut rows = BTreeMap::new();
    let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(doc) = name.strip_suffix(".tsv")
            && doc != "documents"
        {
            rows.insert(doc.to_owned(), read(&path)?);
        }
    }
    let mut texts = BTreeMap::new();
    for doc in spec_coverage::documents(&documents).0 {
        // A text that is not there is a finding of the check, not a crash:
        // most specification texts are fetched, not committed.
        if let Ok(text) = std::fs::read_to_string(root.join(&doc.text)) {
            texts.insert(doc.name, text);
        }
    }
    let mut sources = BTreeMap::new();
    for dir in SOURCE_DIRS {
        walk(root, &root.join(dir), &mut sources);
    }
    Ok(Input {
        documents,
        rows,
        texts,
        sources,
    })
}

fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            // Build output, virtualenvs, and this tool (its tests hold tags
            // as fixtures).
            if !matches!(
                name.as_str(),
                "target" | ".venv" | "spec-coverage" | "__pycache__"
            ) {
                walk(root, &path, out);
            }
        } else if (name.ends_with(".rs") || name.ends_with(".py"))
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            out.insert(rel.to_string_lossy().into_owned(), text);
        }
    }
}
