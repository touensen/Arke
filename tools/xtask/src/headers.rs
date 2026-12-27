// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! `cargo xtask headers`: the copyright and license header of Arke's own source files, which
//! section 7 of the AGPL asks for ("a statement of the additional terms that apply to those files,
//! or a notice indicating where to find the applicable terms"). A test here fails while a file
//! lacks it.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

/// What each file starts with. The SPDX line names only the license, so tools can read it.
const HEADER: &str = "\
// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.
";

/// Files adapted from someone else's, which keep the notice they came with.
const ADAPTED: &[&str] = &["crates/ui/src/text_input.rs"];

/// Adds the header to the files that lack it.
pub(crate) fn cmd_headers() -> Result<()> {
    let root = crate::root();
    for file in without_header(&root)? {
        let path = root.join(&file);
        let text = read(&path)?;
        // As the file ends its lines.
        let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let header = HEADER.replace('\n', eol);
        std::fs::write(&path, format!("{header}{eol}{text}"))
            .with_context(|| format!("writing {}", path.display()))?;
        println!("{file}");
    }
    Ok(())
}

/// The Rust files under `crates/` and `tools/` without the header, relative to `root`.
fn without_header(root: &Path) -> Result<Vec<String>> {
    let mut files = Vec::new();
    for dir in ["crates", "tools"] {
        collect(&root.join(dir), &mut files)?;
    }
    let mut missing = Vec::new();
    for path in files {
        let name = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if !ADAPTED.contains(&name.as_str())
            && !read(&path)?.replace("\r\n", "\n").starts_with(HEADER)
        {
            missing.push(name);
        }
    }
    missing.sort();
    Ok(missing)
}

fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
}

fn collect(dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    let entries = std::fs::read_dir(dir).with_context(|| format!("listing {}", dir.display()))?;
    for entry in entries {
        let path = entry?.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "target") {
                collect(&path, files)?;
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing test should stop right there")]
mod tests {
    use super::*;

    #[test]
    fn every_source_file_has_the_header() {
        let missing = without_header(&crate::root()).unwrap();
        assert!(
            missing.is_empty(),
            "run `cargo xtask headers`; without the header:\n{}",
            missing.join("\n")
        );
    }

    #[test]
    fn adapted_files_are_there() {
        for file in ADAPTED {
            assert!(crate::root().join(file).is_file(), "{file}");
        }
    }
}
