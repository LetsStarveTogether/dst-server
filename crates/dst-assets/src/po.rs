//! Streaming GNU gettext `.po` / `.pot` localization catalog parser.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoEntry {
    /// One-based line of the msgctxt directive in the source file.
    pub line: usize,
    pub msgctxt: String,
    pub msgid: String,
    pub msgstr: String,
}

#[derive(Debug, Clone, Default)]
pub struct PoCatalog {
    entries: Vec<PoEntry>,
    by_context: HashMap<String, usize>,
}

impl PoCatalog {
    /// Parse a GNU gettext `.po` or `.pot` document (handles UTF-8 BOM, CRLF, and multi-line strings).
    pub fn parse(source: &str) -> Result<Self> {
        let source = source.strip_prefix('\u{feff}').unwrap_or(source);
        let mut catalog = Self::default();
        let mut context = None;
        let mut id = None;
        let mut translation = None;
        let mut active: Option<&mut String> = None;
        let mut start = 0;

        let mut flush = |line,
                         context: &mut Option<String>,
                         id: &mut Option<String>,
                         translation: &mut Option<String>| {
            if let (Some(msgctxt), Some(msgid), msgstr) =
                (context.take(), id.take(), translation.take())
                && !msgctxt.is_empty()
            {
                let entry = PoEntry {
                    line,
                    msgctxt,
                    msgid,
                    msgstr: msgstr.unwrap_or_default(),
                };
                if let Some(&idx) = catalog.by_context.get(&entry.msgctxt) {
                    catalog.entries[idx] = entry;
                } else {
                    catalog
                        .by_context
                        .insert(entry.msgctxt.clone(), catalog.entries.len());
                    catalog.entries.push(entry);
                }
            }
        };

        for (n, raw) in source.lines().enumerate() {
            let line = raw.trim();
            if line.starts_with('#') {
                continue;
            }
            if line.starts_with('"') {
                if let Some(field) = &mut active {
                    field.push_str(&parse_po_quoted(line)?);
                }
                continue;
            }
            active = None;
            if line.is_empty() {
                flush(start, &mut context, &mut id, &mut translation);
            } else if let Some(rest) = strip_keyword(line, "msgctxt") {
                flush(start, &mut context, &mut id, &mut translation);
                start = n + 1;
                active = Some(context.insert(parse_po_quoted(rest)?));
            } else if let Some(rest) = strip_keyword(line, "msgid") {
                if translation.is_some() {
                    flush(start, &mut context, &mut id, &mut translation);
                }
                active = Some(id.insert(parse_po_quoted(rest)?));
            } else if let Some(rest) = strip_keyword(line, "msgstr") {
                active = Some(translation.insert(parse_po_quoted(rest)?));
            }
        }
        flush(start, &mut context, &mut id, &mut translation);
        Ok(catalog)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, msgctxt: &str) -> Option<&PoEntry> {
        self.by_context.get(msgctxt).map(|&idx| &self.entries[idx])
    }

    /// Return the localized string if non-empty, otherwise fall back to `msgid`.
    pub fn translate<'a>(&'a self, msgctxt: &str) -> Option<&'a str> {
        let entry = self.get(msgctxt)?;
        if entry.msgstr.is_empty() {
            Some(entry.msgid.as_str())
        } else {
            Some(entry.msgstr.as_str())
        }
    }

    /// Case-insensitive substring search across `msgctxt`, `msgid`, and `msgstr`.
    pub fn search(&self, query: &str, prefix: Option<&str>, limit: usize) -> Vec<PoEntry> {
        if limit == 0 {
            return Vec::new();
        }
        let q = query.trim().to_lowercase();
        let mut results = Vec::new();
        for entry in &self.entries {
            if let Some(pfx) = prefix
                && !entry.msgctxt.starts_with(pfx)
            {
                continue;
            }
            if q.is_empty()
                || entry.msgctxt.to_lowercase().contains(&q)
                || entry.msgid.to_lowercase().contains(&q)
                || entry.msgstr.to_lowercase().contains(&q)
            {
                results.push(entry.clone());
                if results.len() >= limit {
                    break;
                }
            }
        }
        results
    }
}

fn strip_keyword<'a>(line: &'a str, kw: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(kw)?;
    let first = rest.as_bytes().first().copied()?;
    if first == b' ' || first == b'\t' {
        Some(rest.trim())
    } else {
        None
    }
}

fn parse_po_quoted(raw: &str) -> Result<String> {
    let mut chars = raw.chars();
    if chars.next() != Some('"') {
        return Err(Error::invalid_format(format!(
            "invalid .po quoted literal: {raw:?}"
        )));
    }
    let mut out = String::with_capacity(raw.len());
    let mut closed = false;
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                closed = true;
                break;
            }
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => {
                    return Err(Error::invalid_format(format!(
                        "unterminated escape in .po literal: {raw:?}"
                    )));
                }
            },
            other => out.push(other),
        }
    }
    if !closed || chars.next().is_some() {
        return Err(Error::invalid_format(format!(
            "malformed .po quoted literal: {raw:?}"
        )));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_crlf_bom_multiline_escapes_and_duplicates() {
        let sample = "\u{feff}msgid \"\"\r\nmsgstr \"\"\r\n\"POT Version: 2.0\"\r\n\r\n\
            #. STRINGS.NAMES.WENDY\r\n\
            msgctxt\t\"STRINGS.NAMES.WENDY\"\r\n\
            msgid\t\"Wendy\"\r\n\
            msgstr\t\"旧温蒂\"\r\n\r\n\
            msgctxt \"STRINGS.NAMES.WENDY\"\r\n\
            msgid \"Wendy\"\r\n\
            msgstr \"温蒂\"\r\n\r\n\
            msgctxt \"STRINGS.QUOTE\"\r\n\
            msgid \"\"\r\n\"Line 1\\n\"\r\n\"Line \\\\n2 \\\"ok\\\"\"\r\n\
            msgid_plural \"ignored plural\"\r\n\"also ignored\"\r\n\
            msgstr \"\"\r\n";

        let cat = PoCatalog::parse(sample).unwrap();
        assert_eq!(cat.len(), 2);
        assert_eq!(cat.translate("STRINGS.NAMES.WENDY"), Some("温蒂"));
        assert_eq!(
            cat.translate("STRINGS.QUOTE"),
            Some("Line 1\nLine \\n2 \"ok\"")
        );
        assert_eq!(cat.search("温蒂", Some("STRINGS.NAMES."), 10)[0].line, 10);
        assert!(cat.search("温蒂", None, 0).is_empty());
    }

    #[test]
    fn rejects_malformed_po_quotes() {
        assert!(PoCatalog::parse("msgctxt \"A\"\nmsgid \"hello\\\"\nmsgstr \"\"\n").is_err());
        assert!(PoCatalog::parse("msgctxt \"A\"\nmsgid \"a\"junk\"b\"\nmsgstr \"\"\n").is_err());
    }

    #[test]
    #[ignore = "requires a local dst-scripts checkout"]
    fn parses_real_chinese_s_po() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../dst-scripts/scripts/languages/chinese_s.po");
        let text = std::fs::read_to_string(&path).unwrap();
        let cat = PoCatalog::parse(&text).unwrap();
        assert!(cat.len() > 50_000, "unexpected entry count: {}", cat.len());
        assert_eq!(cat.translate("STRINGS.CHARACTER_NAMES.wendy"), Some("温蒂"));
    }
}
