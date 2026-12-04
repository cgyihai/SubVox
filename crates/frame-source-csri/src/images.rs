//! Find the bitmaps `\1img` .. `\4img` name relative to the subtitle, the way
//! a project file finds its footage after the folder has moved.
//!
//! # Why the renderer cannot do it
//!
//! VSFilterMod loads an image tag's file from the path exactly as written,
//! then from the subtitle's own directory joined with it. Through CSRI the
//! subtitle is handed over from memory (`csri_open_mem`), so that directory
//! is empty and only an absolute path ever works: a script whose images were
//! linked as `E:\Subs\Show\Logo\logo_0001.png` stops drawing them the moment
//! the folder is copied to another drive.
//!
//! # What this does
//!
//! Every image path in a `Dialogue` line is resolved here, before the script
//! reaches the renderer, and rewritten to where the file actually is:
//!
//! 1. The path as written, when it is absolute and the file is there. A script
//!    that already works renders exactly as it does in Aegisub.
//! 2. Relative to the subtitle's directory: `Logo\logo_0001.png`,
//!    `.\Logo\logo_0001.png`, `..\Shared\logo.png`.
//! 3. Its trailing components under the subtitle's directory or any directory
//!    above it, longest tail first. This covers a path rooted at the project
//!    folder (`\Show\Logo\logo_0001.png` beside `E:\Subs\Show\show.ass`) and
//!    an absolute path from wherever the project used to live
//!    (`E:\Subs\Show\Logo\logo_0001.png` once it is in `F:\Backup\Show`). A
//!    bare file name is only looked for beside the subtitle, so a stray
//!    `01.png` higher up is never picked.
//!
//! The tag text is parsed the way VSFilterMod's `ParseSSATag` parses it --
//! balanced parentheses, and its comma/backslash rule for where the first
//! parameter ends -- and the replacement keeps that split, so `x,y` offsets
//! after the path mean what they meant before. Names of images embedded in
//! the script's `[Graphics]` section are the renderer's to resolve and are
//! left alone.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
};

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// What [`relink`] found, counted once per distinct path as written.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ImageReport {
    /// Distinct image paths the script names.
    pub referenced: usize,
    /// Paths that were not where they say, and where they were found instead.
    pub relinked: Vec<(String, PathBuf)>,
    /// Paths found nowhere. The renderer then fills the shape with the plain
    /// style colour instead of the image.
    pub missing: Vec<String>,
}

/// Whether any `Dialogue` line draws an external bitmap.
#[must_use]
pub fn mentions_images(script: &str) -> bool {
    script
        .lines()
        .filter(|line| is_dialogue(line))
        .any(|line| !image_paths(line).is_empty())
}

/// Resolves every image path in `script` (as [`crate::encoding::normalise`]
/// returns it) against the location of `subtitle`.
///
/// Returns the script to hand the renderer -- `None` when nothing needed
/// rewriting, which includes a script that is not Unicode text -- and what
/// was found.
#[must_use]
pub fn relink(script: &[u8], subtitle: &Path) -> (Option<Vec<u8>>, ImageReport) {
    let Some(text) = decode(script) else {
        return (None, ImageReport::default());
    };
    let base = std::path::absolute(subtitle)
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| subtitle.parent().map(Path::to_path_buf).unwrap_or_default());
    let mut finder = Finder::new(&base, embedded_graphics(&text));

    let mut out = String::with_capacity(text.len() + 1024);
    let mut report = ImageReport::default();
    let mut seen = HashSet::new();
    let mut changed = false;
    for line in text.split_inclusive('\n') {
        if !is_dialogue(line) {
            out.push_str(line);
            continue;
        }
        let mut copied = 0;
        for ImageRef { path, params } in image_paths(line) {
            let written = &line[path.clone()];
            let found = finder.locate(written);
            let first = seen.insert(written.to_owned());
            if first {
                report.referenced += 1;
            }
            match found {
                Found::AsWritten | Found::Embedded => {}
                Found::Missing => {
                    if first {
                        report.missing.push(written.to_owned());
                    }
                }
                Found::At(location) => {
                    let Some(replacement) = replacement(line, &path, &params, &location) else {
                        if first {
                            report.missing.push(written.to_owned());
                        }
                        continue;
                    };
                    if first {
                        report.relinked.push((written.to_owned(), location));
                    }
                    out.push_str(&line[copied..path.start]);
                    out.push_str(&replacement);
                    copied = path.end;
                    changed = true;
                }
            }
        }
        out.push_str(&line[copied..]);
    }

    if !changed {
        return (None, report);
    }
    let mut bytes = Vec::with_capacity(out.len() + UTF8_BOM.len());
    bytes.extend_from_slice(&UTF8_BOM);
    bytes.extend_from_slice(out.as_bytes());
    (Some(bytes), report)
}

/// The script as text. Only the shapes `normalise` produces are expected; a
/// script it could not decode is not edited.
fn decode(script: &[u8]) -> Option<String> {
    if let Some(rest) = script.strip_prefix(&UTF8_BOM) {
        return std::str::from_utf8(rest).ok().map(str::to_owned);
    }
    let utf16 = |bytes: &[u8], from: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| from([pair[0], pair[1]]))
            .collect();
        String::from_utf16(&units).ok()
    };
    if let Some(rest) = script.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = script.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, u16::from_be_bytes);
    }
    std::str::from_utf8(script).ok().map(str::to_owned)
}

fn is_dialogue(line: &str) -> bool {
    let line = line.trim_start_matches('\u{feff}').trim_start();
    line.get(..9)
        .is_some_and(|head| head.eq_ignore_ascii_case("dialogue:"))
}

/// File names of the images embedded in the `[Graphics]` section.
fn embedded_graphics(script: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut in_graphics = false;
    for line in script.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_graphics = line.eq_ignore_ascii_case("[graphics]");
        } else if in_graphics {
            if let Some((key, name)) = line.split_once(':') {
                if key.trim().eq_ignore_ascii_case("filename") {
                    names.insert(name.trim().to_owned());
                }
            }
        }
    }
    names
}

/// One image tag in a line, as byte ranges within it.
struct ImageRef {
    /// The path: the first parameter as VSFilterMod splits it, trimmed.
    path: Range<usize>,
    /// Everything between the tag's parentheses.
    params: Range<usize>,
}

/// Every image tag in the override blocks of `line`.
fn image_paths(line: &str) -> Vec<ImageRef> {
    let mut paths = Vec::new();
    let mut from = 0;
    while let Some(open) = line[from..].find('{').map(|i| from + i + 1) {
        let close = line[open..].find('}').map_or(line.len(), |i| open + i);
        block_image_paths(line, open..close, &mut paths);
        from = close;
    }
    paths
}

/// `ParseSSATag`'s walk over one override block. Tags other than the image
/// tags are stepped over a character at a time, so the tags nested inside a
/// `\t(...)` are seen too; an image tag's parameters are skipped whole, so
/// the backslashes of its path are not mistaken for tags.
fn block_image_paths(line: &str, block: Range<usize>, paths: &mut Vec<ImageRef>) {
    let text = &line[block.clone()];
    let mut at = 0;
    while let Some(slash) = text[at..].find('\\').map(|i| at + i + 1) {
        let name_end = text[slash..]
            .find(['(', '\\'])
            .map_or(text.len(), |i| slash + i);
        let name = text[slash..name_end].trim();
        let is_image = matches!(name, "1img" | "2img" | "3img" | "4img");
        if !is_image || !text[name_end..].starts_with('(') {
            at = slash;
            continue;
        }
        let params = name_end + 1;
        let mut depth = 1;
        let mut params_end = text.len();
        for (offset, c) in text[params..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        params_end = params + offset;
                        break;
                    }
                }
                _ => {}
            }
        }
        let first = first_param(&text[params..params_end]);
        if !first.is_empty() {
            let start = block.start + params + first.start;
            paths.push(ImageRef {
                path: start..start + first.len(),
                params: block.start + params..block.start + params_end,
            });
        }
        at = params_end;
    }
}

/// Where VSFilterMod's first parameter lies in `params`, trimmed: up to the
/// first comma when no backslash comes before it, otherwise everything.
fn first_param(params: &str) -> Range<usize> {
    let lead = params.len() - params.trim_start().len();
    let trimmed = params.trim();
    let comma = trimmed.find(',');
    let slash = trimmed.find('\\');
    let piece = match comma {
        Some(comma) if slash.is_none_or(|slash| comma < slash) => &trimmed[..comma],
        _ => trimmed,
    };
    let inner_lead = piece.len() - piece.trim_start().len();
    let start = lead + inner_lead;
    start..start + piece.trim().len()
}

/// `location` spelled so that VSFilterMod splits the parameter list exactly
/// as it split the original: backslashes where the original had them (the
/// path then runs to the end of the list, as before), forward slashes where
/// it did not (a following `,x,y` stays separate). `None` if no spelling
/// keeps the split -- a comma in the new path, say.
fn replacement(
    line: &str,
    path: &Range<usize>,
    params: &Range<usize>,
    location: &Path,
) -> Option<String> {
    let written = &line[path.clone()];
    let native = location.to_string_lossy();
    let spelled = if cfg!(windows) && written.contains('\\') {
        native.replace('/', "\\")
    } else {
        native.replace('\\', "/")
    };
    let rewritten = format!(
        "{}{}{}",
        &line[params.start..path.start],
        spelled,
        &line[path.end..params.end]
    );
    let first = first_param(&rewritten);
    (rewritten[first] == spelled).then_some(spelled)
}

enum Found {
    /// The path works as written.
    AsWritten,
    /// Embedded in the script; the renderer's to resolve.
    Embedded,
    At(PathBuf),
    Missing,
}

struct Finder<'a> {
    base: &'a Path,
    embedded: HashSet<String>,
    /// Directory as written -> directory its files were found in.
    moved: HashMap<String, PathBuf>,
    /// Directory as written -> whether it exists. An absent drive or an
    /// unreachable share can take seconds per lookup, so each is asked once.
    written_dirs: HashMap<String, bool>,
}

impl<'a> Finder<'a> {
    fn new(base: &'a Path, embedded: HashSet<String>) -> Self {
        Self {
            base,
            embedded,
            moved: HashMap::new(),
            written_dirs: HashMap::new(),
        }
    }

    fn locate(&mut self, written: &str) -> Found {
        if self.embedded.contains(written) {
            return Found::Embedded;
        }
        let parts: Vec<&str> = written
            .split(['\\', '/'])
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        let Some((&file_name, _)) = parts.split_last() else {
            return Found::Missing;
        };
        let directory = written.rfind(['\\', '/']).map_or("", |end| &written[..end]);

        // 1. As written, when that names one place regardless of the
        //    working directory.
        if is_absolute(written)
            && self.written_dir_exists(directory)
            && Path::new(written).is_file()
        {
            return Found::AsWritten;
        }

        // Another file from a directory already found elsewhere.
        if let Some(moved) = self.moved.get(directory) {
            let candidate = moved.join(file_name);
            if candidate.is_file() {
                return Found::At(candidate);
            }
        }

        // 2. Relative to the subtitle.
        let rooted = written.starts_with(['\\', '/']) || has_drive(written);
        if !rooted {
            let candidate = parts
                .iter()
                .fold(self.base.to_path_buf(), |mut path, part| {
                    if *part == ".." {
                        path.pop();
                    } else {
                        path.push(part);
                    }
                    path
                });
            if candidate.is_file() {
                return self.found(directory, candidate);
            }
        }

        // 3. Trailing components under the subtitle's directory or above it.
        //    Nothing before a `..` can be matched, and a drive or share name
        //    is not a folder.
        let skip = parts
            .iter()
            .rposition(|part| *part == "..")
            .map_or(0, |i| i + 1)
            .max(usize::from(has_drive(written)))
            .max(if is_unc(written) { 2 } else { 0 });
        for start in skip..parts.len() {
            let tail = &parts[start..];
            let bases: Vec<&Path> = if tail.len() > 1 {
                self.base.ancestors().collect()
            } else {
                vec![self.base]
            };
            for base in bases {
                let candidate = tail
                    .iter()
                    .fold(base.to_path_buf(), |path, part| path.join(part));
                if candidate.is_file() {
                    return self.found(directory, candidate);
                }
            }
        }

        // Whatever the renderer itself would find: a relative path against
        // the working directory.
        if !is_absolute(written) && Path::new(written).is_file() {
            return Found::AsWritten;
        }
        Found::Missing
    }

    fn found(&mut self, directory: &str, file: PathBuf) -> Found {
        if let Some(parent) = file.parent() {
            self.moved
                .insert(directory.to_owned(), parent.to_path_buf());
        }
        Found::At(file)
    }

    fn written_dir_exists(&mut self, directory: &str) -> bool {
        if directory.is_empty() {
            return true;
        }
        *self
            .written_dirs
            .entry(directory.to_owned())
            .or_insert_with(|| Path::new(directory).is_dir())
    }
}

/// `E:` at the start.
fn has_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// `\\server\share\...`.
fn is_unc(path: &str) -> bool {
    path.starts_with("\\\\") || path.starts_with("//")
}

/// Names one place whatever the working directory: `E:\...`, `\\server\...`,
/// or on Unix `/...`. `\Show\...` without a drive is not -- it means the
/// root of whichever drive is current, which is the project's folder only by
/// luck.
fn is_absolute(path: &str) -> bool {
    let drive_root = has_drive(path) && matches!(path.as_bytes().get(2), Some(b'\\' | b'/'));
    drive_root || is_unc(path) || (cfg!(unix) && path.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A scratch directory tree, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("bdnify-images-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn file(&self, relative: &str) -> PathBuf {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"png").unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn script(lines: &[&str]) -> Vec<u8> {
        let mut text = String::from("[Script Info]\r\nScriptType: v4.00+\r\n\r\n[Events]\r\n");
        for line in lines {
            text.push_str(line);
            text.push_str("\r\n");
        }
        let mut bytes = UTF8_BOM.to_vec();
        bytes.extend_from_slice(text.as_bytes());
        bytes
    }

    fn text(bytes: &[u8]) -> &str {
        std::str::from_utf8(bytes.strip_prefix(&UTF8_BOM).unwrap()).unwrap()
    }

    #[test]
    fn first_param_follows_vsfiltermod() {
        let p = |s: &str| {
            let r = first_param(s);
            s[r].to_owned()
        };
        assert_eq!(p("a.png"), "a.png");
        assert_eq!(p(" a.png , 10, 20 "), "a.png");
        // A backslash before the first comma swallows the rest.
        assert_eq!(p(r"E:\x\a.png,10,20"), r"E:\x\a.png,10,20");
        assert_eq!(p(r"x/a.png,10,20"), "x/a.png");
    }

    #[test]
    fn finds_tags_but_not_paths_inside_them() {
        let line = r"Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,{\an7\pos(0,0)\1img(E:\a\3img(b).png)\t(0,100,\2img(c.png,1,2))\p1}m 0 0";
        let found: Vec<&str> = image_paths(line)
            .into_iter()
            .map(|r| &line[r.path])
            .collect();
        assert_eq!(found, [r"E:\a\3img(b).png", "c.png"]);
        assert!(image_paths(r"Dialogue: 0,0,0,D,,0,0,0,,\1img(a.png) outside a block").is_empty());
    }

    #[test]
    fn path_rooted_at_the_project_folder() {
        let tree = Scratch::new("rooted");
        let image = tree.file("Show/Logo.HDR/logo_0001.png");
        let subtitle = tree.0.join("Show").join("show.ass");
        let input = script(&[
            r"Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,{\an7\pos(0,0)\1img(\Show\Logo.HDR\logo_0001.png)\p1}m 0 0 l 1 0",
        ]);
        let (out, report) = relink(&input, &subtitle);
        let out = out.expect("rewritten");
        let expected = std::path::absolute(&image).unwrap();
        assert!(
            text(&out).contains(&format!("\\1img({})", expected.display())),
            "{}",
            text(&out)
        );
        assert_eq!(report.referenced, 1);
        assert_eq!(report.relinked.len(), 1);
        assert!(report.missing.is_empty());
    }

    #[test]
    fn relative_path_keeps_offsets_separate() {
        let tree = Scratch::new("relative");
        let image = tree.file("Logo/a.png");
        let subtitle = tree.0.join("show.ass");
        let input = script(&[
            r"Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,{\1img(Logo/a.png,10,20)\p1}m 0 0",
        ]);
        let (out, report) = relink(&input, &subtitle);
        let out = out.expect("rewritten");
        let spelled = std::path::absolute(&image)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        assert!(
            text(&out).contains(&format!("\\1img({spelled},10,20)")),
            "{}",
            text(&out)
        );
        assert_eq!(report.relinked.len(), 1);
    }

    #[test]
    fn parent_directories_are_folded_away() {
        let tree = Scratch::new("parent");
        let image = tree.file("Show/Logo/a.png");
        let subtitle = tree
            .0
            .join("Show")
            .join("Export")
            .join("Test")
            .join("show.ass");
        let input = script(&[
            r"Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,{\1img(..\..\Logo\a.png)\p1}m 0 0",
        ]);
        let (_, report) = relink(&input, &subtitle);
        assert_eq!(
            report.relinked,
            [(
                r"..\..\Logo\a.png".to_owned(),
                std::path::absolute(&image).unwrap()
            )]
        );
    }

    #[test]
    fn absolute_path_from_another_drive() {
        let tree = Scratch::new("moved");
        let image = tree.file("Backup/Show/Logo/a.png");
        let subtitle = tree.0.join("Backup").join("Show").join("show.ass");
        let input = script(&[
            r"Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,{\1img(Q:\Subs\Show\Logo\a.png)\p1}m 0 0",
            r"Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\1img(Q:\Subs\Show\Logo\a.png)\p1}m 0 0",
        ]);
        let (out, report) = relink(&input, &subtitle);
        let out = out.expect("rewritten");
        let expected = std::path::absolute(&image)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let expected = if cfg!(windows) {
            expected
        } else {
            expected.replace('\\', "/")
        };
        assert_eq!(
            text(&out).matches(&format!("\\1img({expected})")).count(),
            2,
            "{}",
            text(&out)
        );
        assert_eq!(report.referenced, 1, "counted once per distinct path");
        assert_eq!(report.relinked.len(), 1);
    }

    #[test]
    fn working_absolute_path_is_left_alone() {
        let tree = Scratch::new("absolute");
        let image = tree.file("Logo/a.png");
        let subtitle = tree.0.join("elsewhere").join("show.ass");
        let line = format!(
            r"Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,{{\1img({})\p1}}m 0 0",
            std::path::absolute(&image).unwrap().display()
        );
        let (out, report) = relink(&script(&[&line]), &subtitle);
        assert!(out.is_none());
        assert_eq!(report.referenced, 1);
        assert!(report.relinked.is_empty() && report.missing.is_empty());
    }

    #[test]
    fn bare_name_is_only_looked_for_beside_the_subtitle() {
        let tree = Scratch::new("bare");
        tree.file("01.png");
        let subtitle = tree.0.join("Show").join("show.ass");
        let input =
            script(&[r"Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,{\1img(01.png)\p1}m 0 0"]);
        let (out, report) = relink(&input, &subtitle);
        assert!(out.is_none());
        assert_eq!(report.missing, ["01.png"]);
    }

    #[test]
    fn missing_embedded_and_comment_lines() {
        let tree = Scratch::new("missing");
        let subtitle = tree.0.join("show.ass");
        let mut input = script(&[
            r"Comment: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,{\1img(gone.png)\p1}m 0 0",
            r"Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,{\1img(inline.png)\2img(gone\x.png)\p1}m 0 0",
        ]);
        input.extend_from_slice(b"\r\n[Graphics]\r\nfilename: inline.png\r\n");
        let (out, report) = relink(&input, &subtitle);
        assert!(out.is_none());
        assert_eq!(report.referenced, 2);
        assert_eq!(report.missing, [r"gone\x.png"]);
    }

    #[test]
    fn utf16_script_is_rewritten_as_utf8() {
        let tree = Scratch::new("utf16");
        tree.file("Logo/a.png");
        let subtitle = tree.0.join("show.ass");
        let line =
            "Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,{\\1img(Logo\\a.png)\\p1}m 0 0\r\n";
        let mut input = vec![0xFF, 0xFE];
        input.extend(line.encode_utf16().flat_map(u16::to_le_bytes));
        let (out, report) = relink(&input, &subtitle);
        assert!(out.unwrap().starts_with(&UTF8_BOM));
        assert_eq!(report.relinked.len(), 1);
    }

    #[test]
    fn mentions_images_ignores_comments() {
        assert!(mentions_images(
            "Dialogue: 0,0,0,D,,0,0,0,,{\\3img(a.png)}x"
        ));
        assert!(!mentions_images(
            "Comment: 0,0,0,D,,0,0,0,,{\\1img(a.png)}x"
        ));
    }
}
