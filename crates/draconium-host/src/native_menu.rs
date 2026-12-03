/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Bounded app-defined menu descriptions, kept separate from Servo's menus.

use std::collections::HashSet;

pub(crate) const MAX_PAYLOAD_BYTES: usize = 48 * 1024;
const MAX_ENTRIES: usize = 64;
const MAX_DEPTH: usize = 3;
const MAX_LABEL_CHARS: usize = 128;
const MAX_COORD: u32 = 1_000_000;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    Item {
        id: String,
        label: String,
        enabled: bool,
        checked: bool,
    },
    Submenu {
        label: String,
        enabled: bool,
        entries: Vec<Entry>,
    },
    Separator,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Request {
    pub x: u32,
    pub y: u32,
    pub entries: Vec<Entry>,
}

fn parse_bool(value: &str) -> Result<bool, &'static str> {
    match value {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err("invalid native menu flag"),
    }
}

pub(crate) fn is_native_label_character(c: char) -> bool {
    !c.is_control()
        && !matches!(
            c,
            '\u{061c}'
                | '\u{200e}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}

fn label(value: &str) -> Result<String, &'static str> {
    if value.trim().is_empty()
        || value.chars().count() > MAX_LABEL_CHARS
        || !value.chars().all(is_native_label_character)
    {
        return Err("invalid native menu label");
    }
    Ok(value.to_owned())
}

fn entries(
    rows: &mut std::iter::Peekable<std::str::Split<'_, char>>,
    depth: usize,
    count: &mut usize,
    ids: &mut HashSet<String>,
) -> Result<Vec<Entry>, &'static str> {
    let mut parsed = Vec::new();
    while let Some(row) = rows.peek().copied() {
        let parts: Vec<_> = row.splitn(6, '\t').collect();
        let level = parts[0]
            .parse::<usize>()
            .map_err(|_| "invalid native menu depth")?;
        if level < depth {
            break;
        }
        if level > depth || depth > MAX_DEPTH || *count >= MAX_ENTRIES {
            return Err("invalid native menu structure");
        }
        rows.next();
        *count += 1;
        let entry = match parts.as_slice() {
            [_, "s"] => Entry::Separator,
            [_, "i", id, enabled, checked, title] => {
                if id.is_empty()
                    || id.len() > 64
                    || !id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
                    || !ids.insert((*id).to_owned())
                {
                    return Err("invalid or duplicate native menu item id");
                }
                Entry::Item {
                    id: (*id).to_owned(),
                    label: label(title)?,
                    enabled: parse_bool(enabled)?,
                    checked: parse_bool(checked)?,
                }
            }
            [_, "m", enabled, title] => Entry::Submenu {
                label: label(title)?,
                enabled: parse_bool(enabled)?,
                entries: entries(rows, depth + 1, count, ids)?,
            },
            _ => return Err("invalid native menu entry"),
        };
        parsed.push(entry);
    }
    if parsed.is_empty() {
        return Err("native menus and submenus must not be empty");
    }
    Ok(parsed)
}

impl Request {
    pub(crate) fn parse(payload: &str) -> Result<Self, &'static str> {
        if payload.len() > MAX_PAYLOAD_BYTES {
            return Err("native menu payload exceeds the size limit");
        }
        let mut rows = payload.split('\n').peekable();
        let (x, y) = rows
            .next()
            .and_then(|row| row.split_once('\t'))
            .ok_or("missing native menu position")?;
        let coord = |value: &str| {
            value
                .parse::<u32>()
                .ok()
                .filter(|n| *n <= MAX_COORD)
                .ok_or("invalid native menu position")
        };
        Ok(Self {
            x: coord(x)?,
            y: coord(y)?,
            entries: entries(&mut rows, 0, &mut 0, &mut HashSet::new())?,
        })
    }

    pub(crate) fn client_anchor(&self, scale: f64, size: (u32, u32)) -> Option<(i32, i32)> {
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let x = (f64::from(self.x) * scale).round();
        let y = (f64::from(self.y) * scale).round();
        (x < f64::from(size.0)
            && y < f64::from(size.1)
            && x <= f64::from(i32::MAX)
            && y <= f64::from(i32::MAX))
        .then_some((x as i32, y as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_items_separators_and_submenus() {
        let req = Request::parse(
            "8\t17\n0\ti\topen\t1\t0\tOpen\n0\ts\n0\tm\t1\tMore\n1\ti\tedit\t0\t1\tEdit",
        )
        .unwrap();
        assert_eq!((req.x, req.y), (8, 17));
        assert_eq!(req.entries.len(), 3);
        assert_eq!(req.entries[1], Entry::Separator);
        assert!(matches!(&req.entries[2], Entry::Submenu { entries, .. }
            if matches!(&entries[..], [Entry::Item { id, enabled: false, checked: true, .. }] if id == "edit")));
    }

    #[test]
    fn rejects_malformed_or_oversized_menus() {
        for input in [
            "-1\t1\n0\ts",
            "1\t1\n1\ts",
            "1\t1\n0\tm\t1\tEmpty",
            "1\t1\n0\ti\tbad id\t1\t0\tOpen",
            "1\t1\n0\ti\topen\t1\t0\t\0Open",
            "1\t1\n0\ti\topen\t1\t0\tOpen\n0\ti\topen\t1\t0\tAgain",
            "1\t1\n0\tm\t1\tA\n1\tm\t1\tB\n2\tm\t1\tC\n3\tm\t1\tD\n4\ts",
        ] {
            assert!(Request::parse(input).is_err(), "{input:?}");
        }
        assert!(Request::parse(&format!("1\t1{}", "\n0\ts".repeat(65))).is_err());
        assert!(Request::parse(&"x".repeat(MAX_PAYLOAD_BYTES + 1)).is_err());
    }

    #[test]
    fn menu_limits_apply_at_the_boundary_and_after_scaling() {
        let label = "界".repeat(MAX_LABEL_CHARS);
        let id = "a".repeat(64);
        let request = Request::parse(&format!("1000000\t2\n0\ti\t{id}\t1\t0\t{label}")).unwrap();
        assert_eq!(
            request.client_anchor(1.0, (1_000_001, 3)),
            Some((1_000_000, 2))
        );
        assert_eq!(request.client_anchor(1.0, (1_000_000, 3)), None);
        assert_eq!(request.client_anchor(f64::NAN, (u32::MAX, u32::MAX)), None);
        assert_eq!(request.client_anchor(3_000.0, (u32::MAX, u32::MAX)), None);
        assert!(Request::parse(&format!("0\t0\n0\ti\t{id}\t1\t0\t{label}界")).is_err());
        assert!(Request::parse("0\t0\n0\ti\tid\t1\t0\tA\u{202e}B").is_err());
        assert!(Request::parse(&format!("0\t0{}", "\n0\ts".repeat(MAX_ENTRIES))).is_ok());
        assert!(Request::parse("0\t0\n0\tm\t1\tA\n1\tm\t1\tB\n2\tm\t1\tC\n3\ts").is_ok());
    }
}
