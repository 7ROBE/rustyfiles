//! Unique sibling naming for same-folder copy/paste and collision-safe Recycle Bin restore
//! (Windows Explorer convention: `name - Copy.ext`, `name - Copy (2).ext`, localized word).

/// Splits `file_name` into `(stem, ext_with_dot)` for copy naming.
/// Directories never split on dots (`"Photos.2024"` stays `("Photos.2024", "")`);
/// leading-dot files like `".gitignore"` stay `(".gitignore", "")`.
pub fn split_for_copy(file_name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (file_name, "");
    }
    match file_name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < file_name.len() => (&file_name[..dot], &file_name[dot..]),
        _ => (file_name, ""),
    }
}

/// Generates a unique Windows Explorer-style copy filename in the same folder:
/// 1. `<stem> - <word><ext>` (e.g. `report - Copy.txt`)
/// 2. `<stem> - <word> (2)<ext>` (e.g. `report - Copy (2).txt`)
/// 3. `<stem> - <word> (3)<ext>`, ...
///
/// `exists` returns `true` if a candidate filename is already taken on disk or reserved in this batch.
pub fn unique_copy_name(
    file_name: &str,
    is_dir: bool,
    copy_word: &str,
    mut exists: impl FnMut(&str) -> bool,
) -> String {
    let word = if copy_word.trim().is_empty() { "Copy" } else { copy_word.trim() };
    let (stem, ext) = split_for_copy(file_name, is_dir);
    let first = format!("{stem} - {word}{ext}");
    if !exists(&first) {
        return first;
    }
    for n in 2u32..100_000 {
        let candidate = format!("{stem} - {word} ({n}){ext}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    format!("{stem} - {word} (copy){ext}")
}

/// Generates a unique non-colliding sibling filename when restoring an item whose original path
/// is currently occupied (`report (2).txt`, `report (3).txt`, ...).
pub fn unique_restore_name(
    file_name: &str,
    is_dir: bool,
    mut exists: impl FnMut(&str) -> bool,
) -> String {
    if !exists(file_name) {
        return file_name.to_string();
    }
    let (stem, ext) = split_for_copy(file_name, is_dir);
    for n in 2u32..100_000 {
        let candidate = format!("{stem} ({n}){ext}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    format!("{stem} (restored){ext}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn files_and_folders_generate_explorer_style_copy_names() {
        let mut taken: HashSet<String> = ["report.txt", "Photos.2024", ".gitignore"]
            .into_iter()
            .map(str::to_lowercase)
            .collect();

        let c1 = unique_copy_name("report.txt", false, "Copy", |n| taken.contains(&n.to_lowercase()));
        assert_eq!(c1, "report - Copy.txt");
        taken.insert(c1.to_lowercase());

        let c2 = unique_copy_name("report.txt", false, "Copy", |n| taken.contains(&n.to_lowercase()));
        assert_eq!(c2, "report - Copy (2).txt");
        taken.insert(c2.to_lowercase());

        let c3 = unique_copy_name("report.txt", false, "Copy", |n| taken.contains(&n.to_lowercase()));
        assert_eq!(c3, "report - Copy (3).txt");

        // Folder names keep dots intact.
        let d1 = unique_copy_name("Photos.2024", true, "Kopya", |n| taken.contains(&n.to_lowercase()));
        assert_eq!(d1, "Photos.2024 - Kopya");

        // Dotfiles don't split on the leading dot.
        let g1 = unique_copy_name(".gitignore", false, "Copy", |n| taken.contains(&n.to_lowercase()));
        assert_eq!(g1, ".gitignore - Copy");

        // Multi-dot filenames split only on the last extension.
        let a1 = unique_copy_name("backup.tar.gz", false, "Copy", |_| false);
        assert_eq!(a1, "backup.tar - Copy.gz");
    }

    #[test]
    fn restore_name_avoids_overwriting_existing_paths() {
        let taken: HashSet<String> = ["notes.md", "notes (2).md"].into_iter().map(str::to_lowercase).collect();
        assert_eq!(unique_restore_name("fresh.md", false, |n| taken.contains(&n.to_lowercase())), "fresh.md");
        assert_eq!(unique_restore_name("notes.md", false, |n| taken.contains(&n.to_lowercase())), "notes (3).md");
    }
}
