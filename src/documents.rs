//! Reads the text of Word, PowerPoint, Excel and OpenDocument files, for the previews.
//! Only the text: pictures and page layout are left out.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use calamine::{Data, Reader as _};
use quick_xml::Reader;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesStart, Event};

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub text: String,
    pub heading: bool,
}

impl Block {
    pub fn body(text: impl Into<String>) -> Self {
        Block { text: text.into(), heading: false }
    }
    pub fn heading(text: impl Into<String>) -> Self {
        Block { text: text.into(), heading: true }
    }
}

/// Shown at the end when there was more.
pub const REST: &str = "The rest isn't shown here. Open the file to see all of it.";

/// Text shown of one document, in bytes.
const MAX_TEXT: usize = 300_000;
/// A part of a document that unpacks to more than this is cut off.
const MAX_PART: u64 = 64 * 1024 * 1024;
const MAX_SHEETS: usize = 20;
const MAX_ROWS: usize = 500;
const MAX_COLUMNS: usize = 40;
/// Widest column of a table, in characters.
const MAX_CELL: usize = 32;
/// Rows of a table in one block. Blocks out of view aren't drawn.
const ROWS_PER_BLOCK: usize = 40;

/// The paragraphs of a document, or `None` if it isn't one or can't be read.
pub fn text(path: &Path, extension: &str) -> Option<Vec<Block>> {
    let mut blocks = match extension {
        "docx" | "docm" | "dotx" => paragraphs(&part(&mut open(path)?, "word/document.xml")?),
        "odt" | "odp" => paragraphs(&part(&mut open(path)?, "content.xml")?),
        "pptx" | "pptm" | "ppsx" | "potx" => slides(&mut open(path)?)?,
        _ => return None,
    };
    let mut total = 0;
    if let Some(end) = blocks.iter().position(|b| {
        total += b.text.len();
        total > MAX_TEXT
    }) {
        blocks.truncate(end.max(1));
        blocks.push(Block::heading(REST));
    }
    Some(blocks)
}

type Archive = zip::ZipArchive<BufReader<File>>;

fn open(path: &Path) -> Option<Archive> {
    zip::ZipArchive::new(BufReader::new(File::open(path).ok()?)).ok()
}

fn part(archive: &mut Archive, name: &str) -> Option<String> {
    let mut bytes = Vec::new();
    archive.by_name(name).ok()?.take(MAX_PART).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The slides in the order they are shown, which isn't always the order of their file names.
fn slides(archive: &mut Archive) -> Option<Vec<Block>> {
    let presentation = part(archive, "ppt/presentation.xml")?;
    let relations = part(archive, "ppt/_rels/presentation.xml.rels")?;
    let mut targets = std::collections::HashMap::new();
    each_element(&relations, "Relationship", |e| {
        if let (Some(id), Some(target)) = (attribute(e, "Id"), attribute(e, "Target")) {
            targets.insert(id, target);
        }
    });
    let mut order = Vec::new();
    each_element(&presentation, "sldId", |e| order.extend(attribute(e, "r:id")));
    let mut blocks = Vec::new();
    for (n, id) in order.iter().enumerate() {
        blocks.push(Block::heading(format!("Slide {}", n + 1)));
        let Some(target) = targets.get(id) else { continue };
        let name = target.strip_prefix('/').map_or_else(|| format!("ppt/{target}"), str::to_string);
        if let Some(slide) = part(archive, &name) {
            blocks.extend(paragraphs(&slide));
        }
    }
    Some(blocks)
}

fn each_element(xml: &str, name: &str, mut found: impl FnMut(&BytesStart)) {
    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) if e.local_name().as_ref() == name => found(&e),
            Ok(Event::Eof) | Err(_) => return,
            _ => {}
        }
    }
}

fn attribute(e: &BytesStart, name: &str) -> Option<String> {
    let value = e.try_get_attribute(name).ok()??;
    Some(value.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok()?.into_owned())
}

/// Collects the paragraphs of Word, PowerPoint and OpenDocument XML. They use the same
/// structure with other names: paragraphs, pieces of text in them, and tables.
#[derive(Default)]
struct Collector {
    out: Vec<Block>,
    /// Paragraphs being read. A text box puts paragraphs inside a paragraph.
    open: Vec<Block>,
    /// Inside an element that holds text directly.
    in_text: usize,
    in_run: usize,
    tables: usize,
    cells: Vec<String>,
    cell: String,
}

impl Collector {
    fn push(&mut self, text: &str) {
        if let Some(p) = self.open.last_mut() {
            p.text.push_str(text);
        }
    }

    fn start(&mut self, e: &BytesStart, empty: bool) {
        let opens = !empty as usize;
        match e.name().as_ref() {
            "w:p" | "a:p" | "text:p" if !empty => self.open.push(Block::body("")),
            "text:h" if !empty => self.open.push(Block::heading("")),
            "w:t" | "a:t" => self.in_text += opens,
            "w:r" | "a:r" => self.in_run += opens,
            "w:tab" if self.in_run > 0 => self.push("    "),
            "text:tab" => self.push("    "),
            "w:br" | "a:br" | "w:cr" | "text:line-break" => self.push("\n"),
            "w:noBreakHyphen" => self.push("-"),
            "text:s" => {
                let n = attribute(e, "text:c").and_then(|c| c.parse().ok()).unwrap_or(1);
                self.push(&" ".repeat(n.min(80)));
            }
            "w:pStyle" => {
                let style = attribute(e, "w:val").unwrap_or_default().to_lowercase();
                // "Titre1" in documents made with French Word.
                if ["heading", "title", "titre"].iter().any(|s| style.starts_with(s))
                    && let Some(p) = self.open.last_mut()
                {
                    p.heading = true;
                }
            }
            "w:numPr" => {
                if let Some(p) = self.open.last_mut().filter(|p| p.text.is_empty() && !p.heading) {
                    p.text.push_str("•  ");
                }
            }
            "w:tbl" | "a:tbl" | "table:table" => self.tables += opens,
            _ => {}
        }
    }

    fn end(&mut self, name: &str) {
        match name {
            "w:p" | "a:p" | "text:p" | "text:h" => {
                let Some(p) = self.open.pop() else { return };
                if self.tables > 0 {
                    if !self.cell.is_empty() && !p.text.is_empty() {
                        self.cell.push(' ');
                    }
                    self.cell.push_str(&p.text.replace('\n', " "));
                } else {
                    self.out.push(p);
                }
            }
            "w:t" | "a:t" => self.in_text = self.in_text.saturating_sub(1),
            "w:r" | "a:r" => self.in_run = self.in_run.saturating_sub(1),
            // Tables inside a cell become part of that cell.
            "w:tc" | "a:tc" | "table:table-cell" if self.tables == 1 => {
                self.cells.push(std::mem::take(&mut self.cell));
            }
            "w:tr" | "a:tr" | "table:table-row" if self.tables == 1 => {
                self.out.push(Block::body(std::mem::take(&mut self.cells).join("  |  ")));
            }
            "w:tbl" | "a:tbl" | "table:table" => self.tables = self.tables.saturating_sub(1),
            _ => {}
        }
    }

    /// OpenDocument has the text right in the paragraph, the others in an element of its own.
    fn takes_text(&self, open_document: bool) -> bool {
        if open_document { !self.open.is_empty() } else { self.in_text > 0 }
    }
}

fn paragraphs(xml: &str) -> Vec<Block> {
    let open_document = xml.contains("<office:document-content");
    let mut c = Collector::default();
    let mut reader = Reader::from_str(xml);
    // Word stores text boxes twice, the second time for old versions. Notes and
    // comments in the middle of a paragraph would be confusing.
    const SKIP: [&str; 5] =
        ["mc:Fallback", "office:annotation", "text:note", "presentation:notes", "text:tracked-changes"];
    let mut skipping = 0;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                if skipping > 0 || SKIP.contains(&e.name().as_ref()) {
                    skipping += 1;
                } else {
                    c.start(&e, false);
                }
            }
            Ok(Event::End(_)) if skipping > 0 => skipping -= 1,
            Ok(Event::Eof) | Err(_) => break,
            _ if skipping > 0 => {}
            Ok(Event::Empty(e)) => c.start(&e, true),
            Ok(Event::End(e)) => c.end(e.name().as_ref()),
            Ok(Event::Text(t)) if c.takes_text(open_document) => {
                let text = t.xml_content(quick_xml::XmlVersion::Implicit1_0);
                c.push(&text);
            }
            // &amp; and the like
            Ok(Event::GeneralRef(r)) if c.takes_text(open_document) => {
                if let Ok(Some(char)) = r.resolve_char_ref() {
                    c.push(char.encode_utf8(&mut [0; 4]));
                } else if let Some(text) = resolve_predefined_entity(&r) {
                    c.push(text);
                }
            }
            _ => {}
        }
    }
    // Keep one blank line between paragraphs that had several.
    let mut out = c.out;
    out.dedup_by(|b, a| a.text.trim().is_empty() && b.text.trim().is_empty());
    out
}

/// The sheets of a spreadsheet as tables of text, for a font with letters of equal width.
pub fn sheets(path: &Path) -> Option<Vec<Block>> {
    let mut book = calamine::open_workbook_auto(path).ok()?;
    let names = book.sheet_names();
    let mut blocks = Vec::new();
    for name in names.iter().take(MAX_SHEETS) {
        let Ok(range) = book.worksheet_range(name) else { continue };
        if names.len() > 1 {
            blocks.push(Block::heading(name));
        }
        let rows: Vec<Vec<(String, bool)>> = range
            .rows()
            .take(MAX_ROWS)
            .map(|row| row.iter().take(MAX_COLUMNS).map(|c| (cell(c), is_number(c))).collect())
            .collect();
        blocks.extend(table(&rows));
        if range.height() > MAX_ROWS || range.width() > MAX_COLUMNS {
            blocks.push(Block::heading(REST));
        }
    }
    if names.len() > MAX_SHEETS {
        blocks.push(Block::heading(REST));
    }
    Some(blocks)
}

fn is_number(c: &Data) -> bool {
    matches!(c, Data::Int(_) | Data::Float(_))
}

fn cell(c: &Data) -> String {
    use calamine::DataType as _;
    let text = match c {
        Data::Empty => String::new(),
        // 0.1 + 0.2 is stored as 0.30000000000000004; Excel shows 15 digits at most.
        Data::Float(f) => {
            let digits = (14 - f.abs().max(1.0).log10().floor() as i32).max(0) as usize;
            let s = format!("{f:.digits$}");
            if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
        }
        Data::DateTime(_) => match c.as_datetime() {
            Some(d) if d.time() == chrono::NaiveTime::MIN => d.format("%Y-%m-%d").to_string(),
            // Times without a date are counted from the end of 1899.
            Some(d) if d.date() < chrono::NaiveDate::from_ymd_opt(1900, 1, 1).expect("a date") => {
                d.format("%H:%M").to_string()
            }
            Some(d) => d.format("%Y-%m-%d %H:%M").to_string(),
            None => c.to_string(),
        },
        _ => c.to_string(),
    };
    let text = text.replace(['\r', '\n', '\t'], " ");
    if text.chars().count() > MAX_CELL { text.chars().take(MAX_CELL - 1).chain(['…']).collect() } else { text }
}

/// Lines up the columns with spaces, numbers to the right.
fn table(rows: &[Vec<(String, bool)>]) -> Vec<Block> {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let width = |c: usize| rows.iter().filter_map(|r| r.get(c)).map(|(s, _)| s.chars().count()).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns).map(width).collect();
    let line = |row: &Vec<(String, bool)>| {
        let mut out = String::new();
        for ((text, number), &w) in row.iter().zip(&widths).filter(|(_, w)| **w > 0) {
            if *number {
                out += &format!("{text:>w$}  ");
            } else {
                out += &format!("{text:<w$}  ");
            }
        }
        out.trim_end().to_string()
    };
    let lines: Vec<String> = rows.iter().map(line).collect();
    lines.chunks(ROWS_PER_BLOCK).map(|c| Block::body(c.join("\n"))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn archive(dir: &Path, name: &str, parts: &[(&str, &str)]) -> std::path::PathBuf {
        let path = dir.join(name);
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        for (name, content) in parts {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    #[test]
    fn word() {
        let dir = tempfile::tempdir().unwrap();
        let xml = r#"<?xml version="1.0"?><w:document><w:body>
            <w:p><w:pPr><w:pStyle w:val="Titre1"/><w:tabs><w:tab w:val="left"/></w:tabs></w:pPr><w:r><w:t>Été &amp; hiver</w:t></w:r></w:p>
            <w:p><w:r><w:t xml:space="preserve">Hello </w:t></w:r><w:r><w:tab/><w:t>world&#33;</w:t><w:br/><w:t>next</w:t></w:r><w:del><w:r><w:delText>gone</w:delText></w:r></w:del></w:p>
            <w:p/><w:p></w:p><w:p></w:p>
            <w:p><w:pPr><w:numPr/></w:pPr><w:r><w:t>item</w:t></w:r></w:p>
            <w:tbl><w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p><w:p><w:r><w:t>b</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>c</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
            <w:p><w:r><mc:AlternateContent><mc:Choice><w:txbxContent><w:p><w:r><w:t>box</w:t></w:r></w:p></w:txbxContent></mc:Choice><mc:Fallback><w:p><w:r><w:t>box</w:t></w:r></w:p></mc:Fallback></mc:AlternateContent></w:r></w:p>
            </w:body></w:document>"#;
        let path = archive(dir.path(), "a.docx", &[("word/document.xml", xml)]);
        let blocks = text(&path, "docx").unwrap();
        let lines: Vec<(&str, bool)> = blocks.iter().map(|b| (b.text.as_str(), b.heading)).collect();
        assert_eq!(
            lines,
            [
                ("Été & hiver", true),
                ("Hello     world!\nnext", false),
                ("", false),
                ("•  item", false),
                ("a b  |  c", false),
                ("box", false),
                ("", false)
            ]
        );
        // Not a document after all.
        std::fs::write(&path, "hello").unwrap();
        assert!(text(&path, "docx").is_none());
    }

    #[test]
    fn slides_in_their_order() {
        let dir = tempfile::tempdir().unwrap();
        let slide = |t: &str| format!("<p:sld><a:p><a:r><a:t>{t}</a:t></a:r></a:p></p:sld>");
        let path = archive(
            dir.path(),
            "a.pptx",
            &[
                (
                    "ppt/presentation.xml",
                    r#"<p:sldIdLst><p:sldId id="1" r:id="rId9"/><p:sldId id="2" r:id="rId3"/></p:sldIdLst>"#,
                ),
                (
                    "ppt/_rels/presentation.xml.rels",
                    r#"<R><Relationship Id="rId3" Target="slides/slide1.xml"/><Relationship Id="rId9" Target="/ppt/slides/slide2.xml"/></R>"#,
                ),
                ("ppt/slides/slide1.xml", &slide("one")),
                ("ppt/slides/slide2.xml", &slide("two")),
            ],
        );
        let lines: Vec<String> = text(&path, "pptx").unwrap().into_iter().map(|b| b.text).collect();
        assert_eq!(lines, ["Slide 1", "two", "Slide 2", "one"]);
    }

    #[test]
    fn open_document() {
        let dir = tempfile::tempdir().unwrap();
        let xml = r#"<office:document-content><text:h>Title</text:h>
            <text:p>one<text:s text:c="2"/><text:span>two &lt;3</text:span><text:note>x</text:note></text:p></office:document-content>"#;
        let path = archive(dir.path(), "a.odt", &[("content.xml", xml)]);
        assert_eq!(text(&path, "odt").unwrap(), [Block::heading("Title"), Block::body("one  two <3")]);
    }

    #[test]
    fn cells_and_tables() {
        assert_eq!(cell(&Data::Float(0.1 + 0.2)), "0.3");
        assert_eq!(cell(&Data::Float(1850.0)), "1850");
        assert_eq!(cell(&Data::Float(-1234567.89)), "-1234567.89");
        assert_eq!(cell(&Data::Float(0.0)), "0");
        assert_eq!(cell(&Data::Float(1e20)), "100000000000000000000");
        assert_eq!(cell(&Data::String("x".repeat(50))).chars().count(), MAX_CELL);
        let rows = [("Rent", "1850"), ("Net", "85")]
            .map(|(a, b)| vec![(a.into(), false), (String::new(), false), (b.into(), true)]);
        assert_eq!(table(&rows), [Block::body("Rent  1850\nNet     85")]);
    }
}
