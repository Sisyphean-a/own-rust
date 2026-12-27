//! 配置文件的三方按行合并与冲突预览。

use std::time::{Duration, Instant};

use similar::{Algorithm, DiffOp, capture_diff_slices_deadline};

const MERGE_DIFF_DEADLINE_MS: u64 = 500;
const PREVIEW_DIFF_DEADLINE_MS: u64 = 200;

const MAX_PREVIEW_LINES: usize = 120;
const MAX_PREVIEW_BYTES: usize = 16 * 1024;
const MAX_PREVIEW_LINE_BYTES: usize = 512;
const TRUNCATION_MARKER: &str = "... 预览已截断\n";
const CONTENT_LINES: usize = MAX_PREVIEW_LINES - 1;
const CONTENT_BYTES: usize = MAX_PREVIEW_BYTES - TRUNCATION_MARKER.len();
const BINARY_DIFF: &str = "二进制内容，无法预览差异\n";

/// 合并 base/local/remote 三方文本。
///
/// 返回 `None` 表示存在二进制内容、JSON 语法错误、重叠修改，或差异计算超时。
pub fn merge(path: &str, base: &[u8], local: &[u8], remote: &[u8]) -> Option<Vec<u8>> {
    let base_text = decode_text(base)?;
    let local_text = decode_text(local)?;
    let remote_text = decode_text(remote)?;

    let json = is_json_path(path);
    if json && !(json_valid(base) && json_valid(local) && json_valid(remote)) {
        return None;
    }

    let merged = if local == remote {
        local.to_vec()
    } else if local == base {
        remote.to_vec()
    } else if remote == base {
        local.to_vec()
    } else {
        merge_text(base_text, local_text, remote_text)?.into_bytes()
    };

    if json && !json_valid(&merged) {
        return None;
    }
    Some(merged)
}

/// 生成紧凑的按行 `+/-` 差异预览，输出行数与字节数均有上限。
pub fn diff(local: &[u8], remote: &[u8]) -> String {
    let Some(local_text) = decode_text(local) else {
        return BINARY_DIFF.to_owned();
    };
    let Some(remote_text) = decode_text(remote) else {
        return BINARY_DIFF.to_owned();
    };

    let local_lines = split_lines(local_text);
    let remote_lines = split_lines(remote_text);
    if local_lines == remote_lines {
        return String::new();
    }

    let ops = capture_diff_slices_deadline(
        Algorithm::Myers,
        &local_lines,
        &remote_lines,
        deadline_after(PREVIEW_DIFF_DEADLINE_MS),
    );
    format_preview(&local_lines, &remote_lines, &ops)
}

fn decode_text(bytes: &[u8]) -> Option<&str> {
    if bytes.contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

fn is_json_path(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.rsplit_once('.')
        .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("json"))
}

fn json_valid(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    serde_json::from_slice::<serde_json::Value>(bytes).is_ok()
}

fn split_lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

fn deadline_after(millis: u64) -> Option<Instant> {
    Instant::now().checked_add(Duration::from_millis(millis))
}

#[derive(Debug)]
struct Edit<'a> {
    start: usize,
    end: usize,
    lines: Vec<&'a str>,
}

fn collect_edits<'a>(base: &[&str], side: &[&'a str]) -> Vec<Edit<'a>> {
    let ops = capture_diff_slices_deadline(
        Algorithm::Myers,
        base,
        side,
        deadline_after(MERGE_DIFF_DEADLINE_MS),
    );
    let mut edits: Vec<Edit<'a>> = Vec::new();
    for op in ops {
        let (start, end, lines): (usize, usize, &[&'a str]) = match op {
            DiffOp::Equal { .. } => continue,
            DiffOp::Delete {
                old_index, old_len, ..
            } => (old_index, old_index + old_len, &[]),
            DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => (old_index, old_index, &side[new_index..new_index + new_len]),
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => (
                old_index,
                old_index + old_len,
                &side[new_index..new_index + new_len],
            ),
        };

        if let Some(last) = edits.last_mut()
            && last.end == start
        {
            last.end = end;
            last.lines.extend_from_slice(lines);
            continue;
        }
        edits.push(Edit {
            start,
            end,
            lines: lines.to_vec(),
        });
    }
    edits
}

fn merge_text(base: &str, local: &str, remote: &str) -> Option<String> {
    let base_lines = split_lines(base);
    let local_lines = split_lines(local);
    let remote_lines = split_lines(remote);

    let local_edits = collect_edits(&base_lines, &local_lines);
    let remote_edits = collect_edits(&base_lines, &remote_lines);
    let combined = combine_edits(local_edits, remote_edits)?;

    let mut output = String::with_capacity(
        base.len()
            .saturating_add(local.len())
            .saturating_add(remote.len()),
    );
    let mut cursor = 0;
    for edit in combined {
        if edit.start < cursor || edit.end > base_lines.len() || edit.start > edit.end {
            return None;
        }
        for line in &base_lines[cursor..edit.start] {
            output.push_str(line);
        }
        for line in &edit.lines {
            output.push_str(line);
        }
        cursor = edit.end;
    }
    for line in &base_lines[cursor..] {
        output.push_str(line);
    }
    Some(output)
}

enum Step {
    TakeLocal,
    TakeRemote,
    Same,
}

fn compare_edits(local: &Edit<'_>, remote: &Edit<'_>) -> Option<Step> {
    if local.start == remote.start && local.end == remote.end {
        return if local.lines == remote.lines {
            Some(Step::Same)
        } else {
            None
        };
    }

    let local_empty = local.start == local.end;
    let remote_empty = remote.start == remote.end;

    match (local_empty, remote_empty) {
        (true, true) => Some(if local.start < remote.start {
            Step::TakeLocal
        } else {
            Step::TakeRemote
        }),
        (true, false) => {
            let point = local.start;
            if point > remote.start && point < remote.end {
                None
            } else if point <= remote.start {
                Some(Step::TakeLocal)
            } else {
                Some(Step::TakeRemote)
            }
        }
        (false, true) => {
            let point = remote.start;
            if point > local.start && point < local.end {
                None
            } else if point <= local.start {
                Some(Step::TakeRemote)
            } else {
                Some(Step::TakeLocal)
            }
        }
        (false, false) => {
            if local.start < remote.end && remote.start < local.end {
                None
            } else if local.end <= remote.start {
                Some(Step::TakeLocal)
            } else {
                Some(Step::TakeRemote)
            }
        }
    }
}

fn combine_edits<'a>(
    local_edits: Vec<Edit<'a>>,
    remote_edits: Vec<Edit<'a>>,
) -> Option<Vec<Edit<'a>>> {
    let mut local = local_edits.into_iter().peekable();
    let mut remote = remote_edits.into_iter().peekable();
    let mut combined = Vec::new();

    while let (Some(local_head), Some(remote_head)) = (local.peek(), remote.peek()) {
        match compare_edits(local_head, remote_head)? {
            Step::TakeLocal => combined.push(local.next().expect("peeked edit")),
            Step::TakeRemote => combined.push(remote.next().expect("peeked edit")),
            Step::Same => {
                combined.push(local.next().expect("peeked edit"));
                remote.next();
            }
        }
    }
    combined.extend(local);
    combined.extend(remote);
    Some(combined)
}

struct Hunk<'a> {
    old_index: usize,
    new_index: usize,
    deleted: Vec<&'a str>,
    inserted: Vec<&'a str>,
}

struct Preview {
    output: String,
    lines: usize,
    truncated: bool,
}

impl Preview {
    fn new() -> Self {
        Self {
            output: String::new(),
            lines: 0,
            truncated: false,
        }
    }

    fn push(&mut self, prefix: &str, line: &str) -> bool {
        if self.truncated {
            return false;
        }
        if self.lines >= CONTENT_LINES {
            self.truncated = true;
            return false;
        }

        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);

        let remaining = CONTENT_BYTES.saturating_sub(self.output.len());
        let overhead = prefix.len() + 1;
        if remaining < overhead {
            self.truncated = true;
            return false;
        }

        let content_limit = (remaining - overhead).min(MAX_PREVIEW_LINE_BYTES);
        let mut piece = line;
        let mut ellipsis = "";
        if line.len() > content_limit {
            if content_limit < 4 {
                self.truncated = true;
                return false;
            }
            piece = truncate_utf8(line, content_limit - "…".len());
            ellipsis = "…";
        }

        self.output.push_str(prefix);
        self.output.push_str(piece);
        self.output.push_str(ellipsis);
        self.output.push('\n');
        self.lines += 1;
        true
    }

    fn write_hunk(&mut self, hunk: &Hunk<'_>) -> bool {
        let old_count = hunk.deleted.len();
        let new_count = hunk.inserted.len();
        let old_start = if old_count == 0 {
            hunk.old_index
        } else {
            hunk.old_index + 1
        };
        let new_start = if new_count == 0 {
            hunk.new_index
        } else {
            hunk.new_index + 1
        };
        let header = format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@");
        if !self.push("", &header) {
            return false;
        }
        for line in &hunk.deleted {
            if !self.push("-", line) {
                return false;
            }
        }
        for line in &hunk.inserted {
            if !self.push("+", line) {
                return false;
            }
        }
        true
    }

    fn finish(mut self) -> String {
        if self.truncated {
            self.output.push_str(TRUNCATION_MARKER);
        }
        self.output
    }
}

fn format_preview(local_lines: &[&str], remote_lines: &[&str], ops: &[DiffOp]) -> String {
    let mut preview = Preview::new();
    let mut hunk: Option<Hunk<'_>> = None;

    'ops: for op in ops {
        match *op {
            DiffOp::Equal { .. } => {
                if let Some(current) = hunk.take()
                    && !preview.write_hunk(&current)
                {
                    break 'ops;
                }
            }
            DiffOp::Delete {
                old_index,
                old_len,
                new_index,
            } => {
                let current = hunk.get_or_insert_with(|| Hunk {
                    old_index,
                    new_index,
                    deleted: Vec::new(),
                    inserted: Vec::new(),
                });
                current
                    .deleted
                    .extend_from_slice(&local_lines[old_index..old_index + old_len]);
            }
            DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => {
                let current = hunk.get_or_insert_with(|| Hunk {
                    old_index,
                    new_index,
                    deleted: Vec::new(),
                    inserted: Vec::new(),
                });
                current
                    .inserted
                    .extend_from_slice(&remote_lines[new_index..new_index + new_len]);
            }
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                let current = hunk.get_or_insert_with(|| Hunk {
                    old_index,
                    new_index,
                    deleted: Vec::new(),
                    inserted: Vec::new(),
                });
                current
                    .deleted
                    .extend_from_slice(&local_lines[old_index..old_index + old_len]);
                current
                    .inserted
                    .extend_from_slice(&remote_lines[new_index..new_index + new_len]);
            }
        }
    }

    if !preview.truncated
        && let Some(current) = hunk
    {
        preview.write_hunk(&current);
    }
    preview.finish()
}

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_disjoint_changes() {
        let base = b"a\nb\nc\nd\n";
        let local = b"A\nb\nc\nd\n";
        let remote = b"a\nb\nc\nD\n";

        assert_eq!(
            merge("config.toml", base, local, remote),
            Some(b"A\nb\nc\nD\n".to_vec())
        );
    }

    #[test]
    fn merges_adjacent_line_changes_and_insertions() {
        let base = b"a\nb\nc\n";
        let local = b"A\nb\nc\n";
        let remote = b"a\nB\nc\n";
        assert_eq!(
            merge("config.txt", base, local, remote),
            Some(b"A\nB\nc\n".to_vec())
        );

        let base = b"a\nb\n";
        let local = b"x\na\nb\n";
        let remote = b"A\nb\n";
        assert_eq!(
            merge("config.txt", base, local, remote),
            Some(b"x\nA\nb\n".to_vec())
        );

        let base = b"a\nb\n";
        let local = b"a\nx\nb\n";
        let remote = b"A\nb\n";
        assert_eq!(
            merge("config.txt", base, local, remote),
            Some(b"A\nx\nb\n".to_vec())
        );
    }

    #[test]
    fn rejects_overlapping_or_ambiguous_edits() {
        let base = b"a\nb\nc\n";
        assert_eq!(merge("x.txt", base, b"X\nb\nc\n", b"Y\nb\nc\n"), None);
        assert_eq!(merge("x.txt", base, b"x\na\nb\nc\n", b"y\na\nb\nc\n"), None);
        assert_eq!(merge("x.txt", base, b"a\n", b"a\nX\nc\n"), None);
        assert_eq!(merge("x.txt", base, b"a\nX\n", b"a\nb\nY\nc\n"), None);
        assert_eq!(merge("x.txt", base, b"a\n", b"a\nX\nY\n"), None);
        assert_eq!(merge("x.txt", b"", b"x\n", b"y\n"), None);
    }

    #[test]
    fn accepts_identical_convergent_edits() {
        assert_eq!(
            merge("x.txt", b"a\nb\n", b"A\nb\n", b"A\nb\n"),
            Some(b"A\nb\n".to_vec())
        );

        let base = b"a\nb\nc\nd\n";
        let local = b"A\nb\nc\nD\n";
        let remote = b"A\nb\nc\nD\n";
        assert_eq!(
            merge("x.txt", base, local, remote),
            Some(b"A\nb\nc\nD\n".to_vec())
        );

        let local = b"A\nb\nc\nd\n";
        let remote = b"A\nb\nC\nd\n";
        assert_eq!(
            merge("x.txt", base, local, remote),
            Some(b"A\nb\nC\nd\n".to_vec())
        );
    }

    #[test]
    fn preserves_exact_line_endings_and_final_newline() {
        let base = b"a\r\nb\r\nc\r\n";
        let local = b"A\r\nb\r\nc\r\n";
        let remote = b"a\r\nb\r\nC\r\n";
        assert_eq!(
            merge("x.txt", base, local, remote),
            Some(b"A\r\nb\r\nC\r\n".to_vec())
        );

        let base = b"a\nb\nc\n";
        let local = b"a\nB\nc\n";
        let remote = b"a\nb\nc";
        assert_eq!(
            merge("x.txt", base, local, remote),
            Some(b"a\nB\nc".to_vec())
        );

        let base = b"a\nb\n";
        assert_eq!(
            merge("x.txt", base, b"a\nb\n", b"a\nb"),
            Some(b"a\nb".to_vec())
        );
    }

    #[test]
    fn handles_fast_paths_and_empty_inputs() {
        let base = b"a\nb\n";
        assert_eq!(merge("x.txt", base, base, base), Some(base.to_vec()));
        assert_eq!(merge("x.txt", base, base, b"z\n"), Some(b"z\n".to_vec()));
        assert_eq!(merge("x.txt", base, b"z\n", base), Some(b"z\n".to_vec()));
        assert_eq!(merge("x.txt", b"", b"", b""), Some(Vec::new()));
        assert_eq!(merge("x.txt", base, b"", base), Some(Vec::new()));
        assert_eq!(merge("x.txt", base, b"", b""), Some(Vec::new()));
        assert_eq!(merge("x.txt", b"", b"", b"new\n"), Some(b"new\n".to_vec()));
    }

    #[test]
    fn rejects_binary_and_invalid_utf8() {
        assert_eq!(merge("x.txt", b"a\0b", b"a\0b", b"a\0b"), None);
        assert_eq!(merge("x.txt", b"a\n", b"\0\n", b"a\n"), None);
        assert_eq!(merge("x.txt", b"a\n", b"a\n", b"\xFF\n"), None);
        assert_eq!(diff(b"a\0b", b"a\n"), BINARY_DIFF);
        assert_eq!(diff(b"a\n", b"\xFF"), BINARY_DIFF);
    }

    #[test]
    fn checks_json_syntax() {
        let base = br#"{
  "a": 1,
  "b": 2,
  "c": 3
}
"#;
        let local = br#"{
  "a": 10,
  "b": 2,
  "c": 3
}
"#;
        let remote = br#"{
  "a": 1,
  "b": 2,
  "c": 30
}
"#;
        let expected = br#"{
  "a": 10,
  "b": 2,
  "c": 30
}
"#;
        assert_eq!(
            merge("conf/config.JSON", base, local, remote),
            Some(expected.to_vec())
        );

        assert_eq!(merge("conf/config.json", b"{}", b"{\"a\": }", b"{}"), None);
        assert_eq!(merge("conf/config.json", b"not json", b"{}", b"{}"), None);
        assert_eq!(merge("conf/config.json", b"{}", b"{}", b"{\"a\":1,}"), None);

        // 非 JSON 路径不做语法检查。
        assert_eq!(
            merge("config.txt", b"a\n", b"A\n", b"a\n"),
            Some(b"A\n".to_vec())
        );
        assert_eq!(
            merge("config.json.bak", b"a\n", b"A\n", b"a\n"),
            Some(b"A\n".to_vec())
        );
    }

    #[test]
    fn accepts_json_with_utf8_bom() {
        let base = b"\xEF\xBB\xBF{\n  \"a\": 1,\n  \"b\": 2\n}\n";
        let local = b"\xEF\xBB\xBF{\n  \"a\": 10,\n  \"b\": 2\n}\n";
        let remote = b"\xEF\xBB\xBF{\n  \"a\": 1,\n  \"b\": 20\n}\n";
        let expected = b"\xEF\xBB\xBF{\n  \"a\": 10,\n  \"b\": 20\n}\n";
        assert_eq!(
            merge("config.json", base, local, remote),
            Some(expected.to_vec())
        );
    }

    #[test]
    fn diff_formats_compact_hunks() {
        assert_eq!(diff(b"a\nb\nc\n", b"a\nb\nc\n"), "");
        assert_eq!(
            diff(b"a\nb\nc\n", b"a\nB\nc\n"),
            "@@ -2,1 +2,1 @@\n-b\n+B\n"
        );
        assert_eq!(
            diff(b"a\nb\nc\n", b"a\nc\nd\n"),
            "@@ -2,1 +1,0 @@\n-b\n@@ -3,0 +3,1 @@\n+d\n"
        );
        assert_eq!(diff(b"", b"x\ny\n"), "@@ -0,0 +1,2 @@\n+x\n+y\n");
    }

    #[test]
    fn diff_limits_preview() {
        let local = (0..1000)
            .map(|index| format!("old-{index}\n"))
            .collect::<String>();
        let remote = (0..1000)
            .map(|index| format!("new-{index}\n"))
            .collect::<String>();
        let preview = diff(local.as_bytes(), remote.as_bytes());
        assert!(preview.len() <= MAX_PREVIEW_BYTES);
        assert!(preview.lines().count() <= MAX_PREVIEW_LINES);
        assert!(preview.ends_with(TRUNCATION_MARKER));
        assert!(preview.starts_with("@@ -1,1000 +1,1000 @@\n-old-0\n"));
    }

    #[test]
    fn diff_truncates_very_long_lines() {
        let local = format!("a{}\n", "x".repeat(5000));
        let remote = format!("b{}\n", "y".repeat(5000));
        let preview = diff(local.as_bytes(), remote.as_bytes());
        assert!(preview.len() <= MAX_PREVIEW_BYTES);
        assert!(preview.contains('…'));
        assert!(
            preview
                .lines()
                .all(|line| line.len() <= MAX_PREVIEW_LINE_BYTES + 1)
        );
    }
}
