//! Tables for the data tools: CSV (RFC 4180), JSON (an array of objects)
//! and JSON Lines, and the one query the tools run over them (select,
//! filter, sort, dedupe, limit). Cells are text; a comparison treats two
//! cells as numbers when both read as numbers.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fmt;

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// A header and rows of the same width.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// The formats a table file can have, by its extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Csv,
    Tsv,
    Json,
    JsonLines,
}

impl Format {
    pub fn of(path: &str) -> Option<Format> {
        let ext = std::path::Path::new(path)
            .extension()?
            .to_string_lossy()
            .to_ascii_lowercase();
        match ext.as_str() {
            "csv" => Some(Format::Csv),
            "tsv" => Some(Format::Tsv),
            "json" => Some(Format::Json),
            "jsonl" | "ndjson" => Some(Format::JsonLines),
            _ => None,
        }
    }

    pub fn parse(self, text: &str) -> Result<Table, String> {
        match self {
            Format::Csv => parse_delimited(text, ','),
            Format::Tsv => parse_delimited(text, '\t'),
            Format::Json => {
                let items: Vec<Record> = serde_json::from_str(text)
                    .map_err(|e| format!("JSON for a table is an array of objects: {e}"))?;
                Ok(from_records(items))
            }
            Format::JsonLines => {
                let mut items = Vec::new();
                for (n, line) in text.lines().enumerate() {
                    if line.trim().is_empty() {
                        continue;
                    }
                    items.push(
                        serde_json::from_str(line)
                            .map_err(|e| format!("line {}: an object is expected: {e}", n + 1))?,
                    );
                }
                Ok(from_records(items))
            }
        }
    }

    pub fn write(self, t: &Table) -> String {
        match self {
            Format::Csv => write_delimited(t, ','),
            Format::Tsv => write_delimited(t, '\t'),
            Format::Json => {
                let records: Vec<String> = t.rows.iter().map(|r| record_json(t, r)).collect();
                if records.is_empty() {
                    "[]\n".into()
                } else {
                    format!("[\n  {}\n]\n", records.join(",\n  "))
                }
            }
            Format::JsonLines => t.rows.iter().map(|r| record_json(t, r) + "\n").collect(),
        }
    }
}

/// Read CSV (or TSV): the first record is the header. Quoted fields may
/// hold the delimiter, `""` for a quote, and line breaks; CRLF and LF both
/// end records; a UTF-8 byte-order mark is skipped. A row shorter than the
/// header is padded with empty cells; a longer one is an error.
pub fn parse_delimited(text: &str, delim: char) -> Result<Table, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // Each record, and whether any of its fields was quoted (a quoted
    // empty field is a cell; an unquoted empty line is no record).
    let mut records: Vec<(Vec<String>, bool)> = Vec::new();
    let mut record: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    let mut in_quotes = false;
    let mut quoted = false;
    let mut record_quoted = false;
    let mut line = 1usize;
    let mut any = false;
    while let Some(c) = chars.next() {
        any = true;
        if in_quotes {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => in_quotes = false,
                c => {
                    if c == '\n' {
                        line += 1;
                    }
                    field.push(c);
                }
            }
            continue;
        }
        match c {
            '"' if field.is_empty() && !quoted => {
                in_quotes = true;
                quoted = true;
                record_quoted = true;
            }
            '"' => return Err(format!("line {line}: a quote inside an unquoted field")),
            c if c == delim => {
                record.push(std::mem::take(&mut field));
                quoted = false;
            }
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => {
                record.push(std::mem::take(&mut field));
                records.push((std::mem::take(&mut record), record_quoted));
                quoted = false;
                record_quoted = false;
                line += 1;
            }
            c if quoted => {
                return Err(format!(
                    "line {line}: {c:?} after a closing quote (a quote inside a field is written \"\")"
                ));
            }
            c => field.push(c),
        }
    }
    if in_quotes {
        return Err(format!("line {line}: a quoted field is never closed"));
    }
    if any && (!field.is_empty() || !record.is_empty() || quoted) {
        record.push(field);
        records.push((record, record_quoted));
    }
    // Blank lines carry no record.
    let mut it = records
        .into_iter()
        .filter(|(r, q)| *q || !(r.len() == 1 && r[0].is_empty()))
        .map(|(r, _)| r);
    let columns = it.next().unwrap_or_default();
    let width = columns.len();
    let mut rows = Vec::new();
    for (n, mut r) in it.enumerate() {
        if r.len() > width {
            return Err(format!(
                "row {} has {} fields; the header has {width}",
                n + 1,
                r.len()
            ));
        }
        r.resize(width, String::new());
        rows.push(r);
    }
    Ok(Table { columns, rows })
}

pub fn write_delimited(t: &Table, delim: char) -> String {
    let field = |s: &str| {
        if s.contains(delim) || s.contains('"') || s.contains('\n') || s.contains('\r') {
            format!("\"{}\"", s.replace('"', "\"\""))
        } else if s.is_empty() && t.columns.len() == 1 {
            // A lone empty cell would read back as a blank line.
            "\"\"".to_string()
        } else {
            s.to_string()
        }
    };
    let mut out = String::new();
    for r in std::iter::once(&t.columns).chain(t.rows.iter()) {
        let cells: Vec<String> = r.iter().map(|c| field(c)).collect();
        out.push_str(&cells.join(&delim.to_string()));
        out.push('\n');
    }
    out
}

/// A JSON object with its keys in the document's order (a column order is
/// the user's, not the alphabet's).
struct Record(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Record {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = Record;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Record, A::Error> {
                let mut fields = Vec::new();
                while let Some((k, v)) = m.next_entry::<String, Value>()? {
                    fields.push((k, v));
                }
                Ok(Record(fields))
            }
        }
        d.deserialize_map(Fields)
    }
}

/// Objects to a table: columns in first-seen key order. Strings are cells
/// as they are; other values their JSON text (null is empty). A key given
/// twice keeps its last value, as JSON parsers do.
fn from_records(items: Vec<Record>) -> Table {
    let mut columns: Vec<String> = Vec::new();
    for Record(fields) in &items {
        for (k, _) in fields {
            if !columns.contains(k) {
                columns.push(k.clone());
            }
        }
    }
    let rows = items
        .iter()
        .map(|Record(fields)| {
            columns
                .iter()
                .map(
                    |c| match fields.iter().rev().find(|(k, _)| k == c).map(|(_, v)| v) {
                        None | Some(Value::Null) => String::new(),
                        Some(Value::String(s)) => s.clone(),
                        Some(v) => v.to_string(),
                    },
                )
                .collect()
        })
        .collect();
    Table { columns, rows }
}

/// One row as a JSON object, keys in column order. A cell becomes a
/// number or a boolean only when it reads back as exactly the same text,
/// so converting back loses nothing.
fn record_json(t: &Table, row: &[String]) -> String {
    let fields: Vec<String> = t
        .columns
        .iter()
        .zip(row)
        .map(|(c, cell)| {
            format!(
                "{}: {}",
                serde_json::to_string(c).expect("strings serialize"),
                serde_json::to_string(&cell_value(cell)).expect("plain values serialize")
            )
        })
        .collect();
    format!("{{{}}}", fields.join(", "))
}

fn cell_value(cell: &str) -> Value {
    if cell == "true" || cell == "false" {
        return Value::Bool(cell == "true");
    }
    if let Ok(i) = cell.parse::<i64>()
        && i.to_string() == cell
    {
        return Value::from(i);
    }
    if let Ok(f) = cell.parse::<f64>()
        && f.is_finite()
        && serde_json::to_string(&f).is_ok_and(|s| s == cell)
    {
        return Value::from(f);
    }
    Value::String(cell.to_string())
}

/// How a filter compares a cell with its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Contains,
    StartsWith,
    EndsWith,
    Empty,
    NotEmpty,
}

/// Keep rows whose `column` compares with `value` so.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RowFilter {
    pub column: String,
    pub op: FilterOp,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SortKey {
    pub column: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub desc: bool,
}

/// Select columns, keep matching rows, sort, drop repeated rows, limit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query {
    pub select: Vec<String>,
    pub filter: Vec<RowFilter>,
    pub sort: Vec<SortKey>,
    pub dedupe: bool,
    pub limit: Option<usize>,
}

/// Two cells in order: as numbers when both are, else as text.
pub fn compare_cells(a: &str, b: &str) -> Ordering {
    match (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
        (Ok(x), Ok(y)) if x.is_finite() && y.is_finite() => x.total_cmp(&y),
        _ => a.cmp(b),
    }
}

fn holds(cell: &str, f: &RowFilter) -> bool {
    let ord = || compare_cells(cell, &f.value);
    match f.op {
        FilterOp::Eq => ord() == Ordering::Equal,
        FilterOp::Ne => ord() != Ordering::Equal,
        FilterOp::Lt => ord() == Ordering::Less,
        FilterOp::Le => ord() != Ordering::Greater,
        FilterOp::Gt => ord() == Ordering::Greater,
        FilterOp::Ge => ord() != Ordering::Less,
        FilterOp::Contains => cell.to_lowercase().contains(&f.value.to_lowercase()),
        FilterOp::StartsWith => cell.starts_with(&f.value),
        FilterOp::EndsWith => cell.ends_with(&f.value),
        FilterOp::Empty => cell.trim().is_empty(),
        FilterOp::NotEmpty => !cell.trim().is_empty(),
    }
}

/// Run `q` over `t`: the result, and how many rows matched the filters.
pub fn query(t: &Table, q: &Query) -> Result<(Table, usize), String> {
    let col = |name: &str| {
        t.columns
            .iter()
            .position(|c| c == name)
            .ok_or_else(|| format!("no column {name:?} (columns: {})", t.columns.join(", ")))
    };
    let filters: Vec<(usize, &RowFilter)> = q
        .filter
        .iter()
        .map(|f| col(&f.column).map(|i| (i, f)))
        .collect::<Result<_, _>>()?;
    let sorts: Vec<(usize, bool)> = q
        .sort
        .iter()
        .map(|s| col(&s.column).map(|i| (i, s.desc)))
        .collect::<Result<_, _>>()?;
    let picked: Vec<usize> = if q.select.is_empty() {
        (0..t.columns.len()).collect()
    } else {
        q.select.iter().map(|c| col(c)).collect::<Result<_, _>>()?
    };
    let mut rows: Vec<&Vec<String>> = t
        .rows
        .iter()
        .filter(|r| filters.iter().all(|(i, f)| holds(&r[*i], f)))
        .collect();
    let matched = rows.len();
    // A stable sort keeps the file's order among equal keys.
    rows.sort_by(|a, b| {
        for (i, desc) in &sorts {
            let o = compare_cells(&a[*i], &b[*i]);
            let o = if *desc { o.reverse() } else { o };
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    });
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for r in rows {
        let row: Vec<String> = picked.iter().map(|i| r[*i].clone()).collect();
        if q.dedupe && !seen.insert(row.clone()) {
            continue;
        }
        out.push(row);
        if q.limit.is_some_and(|l| out.len() >= l) {
            break;
        }
    }
    let columns = picked.iter().map(|i| t.columns[*i].clone()).collect();
    Ok((Table { columns, rows: out }, matched))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn t(cols: &[&str], rows: &[&[&str]]) -> Table {
        Table {
            columns: cols.iter().map(|s| s.to_string()).collect(),
            rows: rows
                .iter()
                .map(|r| r.iter().map(|s| s.to_string()).collect())
                .collect(),
        }
    }

    #[test]
    fn csv_reads_quotes_newlines_crlf_and_a_bom() {
        let text = "\u{feff}name,note,amount\r\n\"Smith, Jo\",\"said \"\"hi\"\"\nand left\",12.5\r\nLee,,3\n\n";
        let got = parse_delimited(text, ',').unwrap();
        assert_eq!(
            got,
            t(
                &["name", "note", "amount"],
                &[
                    &["Smith, Jo", "said \"hi\"\nand left", "12.5"],
                    &["Lee", "", "3"]
                ]
            )
        );
        // Short rows are padded; long ones refused; stray quotes refused.
        assert_eq!(parse_delimited("a,b\n1\n", ',').unwrap().rows, [["1", ""]]);
        assert!(
            parse_delimited("a,b\n1,2,3\n", ',')
                .unwrap_err()
                .contains("3 fields")
        );
        assert!(
            parse_delimited("a\nx\"y\n", ',')
                .unwrap_err()
                .contains("quote")
        );
        assert!(
            parse_delimited("a\n\"open\n", ',')
                .unwrap_err()
                .contains("never closed")
        );
        assert!(
            parse_delimited("a\n\"x\"y\n", ',')
                .unwrap_err()
                .contains("closing quote")
        );
        assert_eq!(parse_delimited("", ',').unwrap(), Table::default());
    }

    #[test]
    fn records_convert_both_ways_without_losing_text() {
        let csv = "id,price,ok,code,name\n1,2.50,true,007,\"A, B\"\n2,3.5,false,10,\n";
        let table = Format::Csv.parse(csv).unwrap();
        let json = Format::Json.write(&table);
        let v: Value = serde_json::from_str(&json).unwrap();
        // Numbers only where they read back the same: 2.50 and 007 stay text.
        assert_eq!(v[0]["id"], 1);
        assert_eq!(v[0]["price"], "2.50");
        assert_eq!(v[1]["price"], 3.5);
        assert_eq!(v[0]["ok"], true);
        assert_eq!(v[0]["code"], "007");
        assert_eq!(Format::Json.parse(&json).unwrap(), table);
        let lines = Format::JsonLines.write(&table);
        assert_eq!(lines.lines().count(), 2);
        assert_eq!(Format::JsonLines.parse(&lines).unwrap(), table);
        assert_eq!(Format::Csv.write(&table), csv);
        // Objects with different keys: columns in first-seen order.
        let mixed = Format::Json
            .parse(r#"[{"z":1},{"b":null,"z":{"x":1}}]"#)
            .unwrap();
        assert_eq!(mixed, t(&["z", "b"], &[&["1", ""], &[r#"{"x":1}"#, ""]]));
        assert!(
            Format::Json
                .parse("[1,2]")
                .unwrap_err()
                .contains("expected an object")
        );
        assert_eq!(Format::Json.write(&Table::default()), "[]\n");
        assert_eq!(Format::of("x/Data.CSV"), Some(Format::Csv));
        assert_eq!(Format::of("notes.txt"), None);
    }

    #[test]
    fn a_query_filters_sorts_numerically_dedupes_and_limits() {
        let table = t(
            &["region", "rep", "sales"],
            &[
                &["west", "ana", "900"],
                &["east", "bo", "1200"],
                &["west", "cy", "80"],
                &["east", "bo", "1200"],
                &["north", "di", ""],
            ],
        );
        let q = Query {
            select: vec!["rep".into(), "sales".into()],
            filter: vec![RowFilter {
                column: "sales".into(),
                op: FilterOp::Ge,
                value: "100".into(),
            }],
            sort: vec![SortKey {
                column: "sales".into(),
                desc: true,
            }],
            dedupe: true,
            limit: Some(10),
        };
        let (out, matched) = query(&table, &q).unwrap();
        assert_eq!(matched, 3, "1200, 900 and the repeated 1200");
        assert_eq!(
            out,
            t(&["rep", "sales"], &[&["bo", "1200"], &["ana", "900"]])
        );
        // Text order is not number order: "80" < "900" only as numbers.
        let (asc, _) = query(
            &table,
            &Query {
                sort: vec![SortKey {
                    column: "sales".into(),
                    desc: false,
                }],
                filter: vec![RowFilter {
                    column: "sales".into(),
                    op: FilterOp::NotEmpty,
                    value: String::new(),
                }],
                limit: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(asc.rows[0][2], "80");
        assert_eq!(asc.rows[1][2], "900");
        let err = query(
            &table,
            &Query {
                select: vec!["revenue".into()],
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.contains("no column \"revenue\"") && err.contains("region, rep, sales"));
    }

    fn cell() -> impl Strategy<Value = String> {
        proptest::string::string_regex("[a-z ,\"\n\r\t0-9é]{0,8}").unwrap()
    }

    proptest! {
        #[test]
        fn csv_and_tsv_round_trip_any_table(
            cols in 1usize..5,
            rows in proptest::collection::vec(proptest::collection::vec(cell(), 5), 0..6),
            header in proptest::collection::vec(cell(), 5),
        ) {
            let table = Table {
                columns: header[..cols].to_vec(),
                rows: rows.into_iter().map(|r| r[..cols].to_vec()).collect(),
            };
            // A header of one empty cell reads as "no table": skip it.
            prop_assume!(!(cols == 1 && table.columns[0].is_empty()));
            for (f, d) in [(Format::Csv, ','), (Format::Tsv, '\t')] {
                let text = f.write(&table);
                prop_assert_eq!(parse_delimited(&text, d).unwrap(), table.clone());
            }
        }
    }
}
