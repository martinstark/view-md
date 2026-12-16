use crate::doc::{Block, CellAlign, Doc, Inline};
use roxmltree::{Document, Node};
use std::{collections::HashMap, error::Error, fs::File, io::Read, path::Path};
use tempfile::TempDir;
use zip::{ZipArchive, result::ZipError};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Element<'a> = Node<'a, 'a>;

fn child<'a>(n: Element<'a>, name: &str) -> Option<Element<'a>> {
  n.children().find(|c| c.has_tag_name(name))
}
fn attr<'a>(n: Element<'a>, name: &str) -> Option<&'a str> {
  n.attributes().find(|a| a.name() == name).map(|a| a.value())
}
fn val<'a>(n: Element<'a>, name: &str) -> Option<&'a str> {
  attr(child(n, name)?, "val")
}

#[derive(Default)]
struct Format {
  headings: HashMap<String, u8>,
  ordered: HashMap<(String, u8), bool>,
  links: HashMap<String, String>,
  images: HashMap<String, String>,
}

fn heading(name: &str) -> Option<u8> {
  let s = name.to_ascii_lowercase();
  if s == "title" {
    return Some(1);
  }
  Some(
    s.strip_prefix("heading")?
      .trim()
      .parse::<u8>()
      .ok()?
      .clamp(1, 6),
  )
}

impl Format {
  fn styles(&mut self, xml: &str) -> Result<()> {
    for s in Document::parse(xml)?
      .root_element()
      .children()
      .filter(|n| n.has_tag_name("style"))
    {
      if let Some(id) = attr(s, "styleId") {
        let outline = child(s, "pPr")
          .and_then(|p| val(p, "outlineLvl"))
          .and_then(|v| v.parse::<u8>().ok())
          .filter(|v| *v < 9);
        if let Some(level) = outline
          .map(|v| (v + 1).min(6))
          .or_else(|| heading(val(s, "name").unwrap_or(id)))
        {
          self.headings.insert(id.into(), level);
        }
      }
    }
    Ok(())
  }
  fn numbering(&mut self, xml: &str) -> Result<()> {
    let doc = Document::parse(xml)?;
    let root = doc.root_element();
    let mut formats = HashMap::new();
    for n in root.children().filter(|n| n.has_tag_name("abstractNum")) {
      for l in n.children().filter(|n| n.has_tag_name("lvl")) {
        let level = attr(l, "ilvl")
          .and_then(|v| v.parse::<u8>().ok())
          .unwrap_or(0);
        formats.insert(
          (attr(n, "abstractNumId"), level),
          !matches!(val(l, "numFmt"), Some("bullet" | "none") | None),
        );
      }
    }
    for n in root.children().filter(|n| n.has_tag_name("num")) {
      if let Some(id) = attr(n, "numId") {
        for level in 0..9 {
          if let Some(&ordered) = formats.get(&(val(n, "abstractNumId"), level)) {
            self.ordered.insert((id.into(), level), ordered);
          }
        }
      }
    }
    Ok(())
  }
  fn paragraph(&self, p: Element) -> Vec<Inline> {
    let mut out = vec![];
    for r in p.descendants().filter(|n| n.has_tag_name("r")) {
      if r
        .ancestors()
        .any(|a| matches!(a.tag_name().name(), "del" | "moveFrom" | "Fallback"))
      {
        continue;
      }
      let props = child(r, "rPr");
      let enabled = |name| {
        props
          .and_then(|pr| child(pr, name))
          .is_some_and(|n| !matches!(attr(n, "val"), Some("0" | "false" | "off")))
      };
      if enabled("vanish") {
        continue;
      }
      let mut parts = vec![];
      for n in r.children().filter(Node::is_element) {
        match n.tag_name().name() {
          "t" => parts.push(Inline::Text(n.text().unwrap_or("").into())),
          "tab" => parts.push(Inline::Text("    ".into())),
          "br" | "cr" => parts.push(Inline::HardBreak),
          "noBreakHyphen" => parts.push(Inline::Text("‑".into())),
          "drawing" | "pict" => {
            let alt = n
              .descendants()
              .find_map(|a| attr(a, "descr"))
              .unwrap_or("Image");
            let src = n
              .descendants()
              .find_map(|a| match a.tag_name().name() {
                "blip" => attr(a, "embed"),
                "imagedata" => attr(a, "id"),
                _ => None,
              })
              .and_then(|id| self.images.get(id));
            if let Some(src) = src {
              out.append(&mut parts);
              out.push(Inline::Image {
                src: src.clone(),
                alt: alt.into(),
              });
            } else {
              parts.push(Inline::Text(format!("[{alt}]")))
            }
          }
          _ => {}
        }
      }
      if parts.is_empty() {
        continue;
      }
      if enabled("b") {
        parts = vec![Inline::Strong(parts)]
      }
      if enabled("i") {
        parts = vec![Inline::Em(parts)]
      }
      if enabled("strike") {
        parts = vec![Inline::Strike(parts)]
      }
      if let Some(href) = r
        .ancestors()
        .find(|a| a.has_tag_name("hyperlink"))
        .and_then(|a| attr(a, "id"))
        .and_then(|id| self.links.get(id))
      {
        parts = vec![Inline::Link {
          href: href.clone(),
          kids: parts,
        }];
      }
      out.extend(parts);
    }
    out
  }
  fn table(&self, t: Element) -> Option<Block> {
    let mut rows: Vec<Vec<_>> = t
      .children()
      .filter(|n| n.has_tag_name("tr"))
      .map(|r| {
        r.children()
          .filter(|n| n.has_tag_name("tc"))
          .map(|c| {
            let mut cell = vec![];
            for p in c.descendants().filter(|n| n.has_tag_name("p")) {
              if !cell.is_empty() {
                cell.push(Inline::HardBreak)
              }
              cell.extend(self.paragraph(p));
            }
            cell
          })
          .collect()
      })
      .collect();
    let width = rows.iter().map(Vec::len).max()?;
    if width == 0 {
      return None;
    }
    if width > 128 || width * rows.len() > 100_000 {
      return Some(Block::Paragraph(vec![Inline::Text(
        "[Table too large to display]".into(),
      )]));
    }
    for row in &mut rows {
      row.resize_with(width, Vec::new)
    }
    Some(Block::Table {
      aligns: vec![CellAlign::Left; width],
      head: rows.remove(0),
      rows,
    })
  }

  fn document(&self, xml: &str) -> Result<Doc> {
    let doc = Document::parse(xml)?;
    let body = child(doc.root_element(), "body").ok_or("Missing Word document body")?;
    let mut blocks = vec![];
    let mut counts = HashMap::new();
    for p in body
      .descendants()
      .filter(|n| matches!(n.tag_name().name(), "p" | "tbl"))
    {
      if p.ancestors().skip(1).any(|a| {
        matches!(
          a.tag_name().name(),
          "tbl" | "p" | "del" | "moveFrom" | "Fallback"
        )
      }) {
        continue;
      }
      if p.has_tag_name("tbl") {
        blocks.extend(self.table(p));
        continue;
      }
      let props = child(p, "pPr");
      let style = props.and_then(|a| val(a, "pStyle")).unwrap_or("");
      let level = self.headings.get(style).copied().or_else(|| heading(style));
      let mut line = vec![];
      if let Some(num) = props
        .and_then(|a| child(a, "numPr"))
        .filter(|n| val(*n, "numId").unwrap_or("0") != "0")
      {
        let id = val(num, "numId").unwrap();
        let depth = val(num, "ilvl")
          .and_then(|v| v.parse::<u8>().ok())
          .unwrap_or(0)
          .min(8);
        let marker = if self.ordered.get(&(id.into(), depth)) == Some(&true) {
          for d in depth + 1..9 {
            counts.remove(&(id, d));
          }
          let count = counts.entry((id, depth)).or_insert(0);
          *count += 1;
          format!("{count}.")
        } else {
          "•".into()
        };
        line.push(Inline::Text(format!(
          "{}{marker}  ",
          "    ".repeat(depth as usize)
        )));
      }
      let flush = |line: &mut Vec<Inline>, blocks: &mut Vec<Block>| {
        if line.is_empty() {
          return;
        }
        let inlines = std::mem::take(line);
        blocks.push(match level {
          Some(level) => Block::Heading { level, inlines },
          None => Block::Paragraph(inlines),
        });
      };
      for part in self.paragraph(p) {
        if let Inline::Image { src, alt } = part {
          flush(&mut line, &mut blocks);
          blocks.push(Block::Image { src, alt });
        } else {
          line.push(part)
        }
      }
      flush(&mut line, &mut blocks);
    }
    Ok(Doc { blocks })
  }
}

fn part(zip: &mut ZipArchive<File>, name: &str, limit: u64) -> Result<Option<Vec<u8>>> {
  let entry = match zip.by_name(name) {
    Ok(e) => e,
    Err(ZipError::FileNotFound) => return Ok(None),
    Err(e) => return Err(e.into()),
  };
  if entry.size() > limit {
    return Err(format!("{name} exceeds size limit").into());
  }
  let mut buf = Vec::with_capacity(entry.size() as usize);
  entry.take(limit + 1).read_to_end(&mut buf)?;
  if buf.len() as u64 > limit {
    return Err("DOCX part exceeds size limit".into());
  }
  Ok(Some(buf))
}

/// Keeps extracted media alive until the viewer exits or loads a new revision.
pub(crate) struct Media(Option<TempDir>);

impl Media {
  pub fn path(&self) -> Option<std::path::PathBuf> {
    self.0.as_ref().map(|dir| dir.path().to_owned())
  }
}

pub(crate) fn load(path: &Path) -> Result<(Doc, Media)> {
  let (doc, dir) = read(File::open(path)?)?;
  crate::trace!("docx_loaded blocks={}", doc.blocks.len());
  Ok((doc, Media(dir)))
}

fn read(file: File) -> Result<(Doc, Option<TempDir>)> {
  let mut zip = ZipArchive::new(file)?;
  let mut fmt = Format::default();
  let mut dir = None;
  if let Some(data) = part(&mut zip, "word/styles.xml", 4 << 20)? {
    fmt.styles(std::str::from_utf8(&data)?)?;
  }
  if let Some(data) = part(&mut zip, "word/numbering.xml", 4 << 20)? {
    fmt.numbering(std::str::from_utf8(&data)?)?;
  }
  let xml = part(&mut zip, "word/document.xml", 32 << 20)?.ok_or("Missing word/document.xml")?;
  let xml = std::str::from_utf8(&xml)?;
  if let Some(data) = part(&mut zip, "word/_rels/document.xml.rels", 4 << 20)? {
    let mut budget = 64 << 20;
    for rel in Document::parse(std::str::from_utf8(&data)?)?
      .root_element()
      .children()
    {
      let (Some(id), Some(target), Some(kind)) =
        (attr(rel, "Id"), attr(rel, "Target"), attr(rel, "Type"))
      else {
        continue;
      };
      if kind.ends_with("/hyperlink")
        && (target.starts_with("https://") || target.starts_with("http://"))
      {
        fmt.links.insert(id.into(), target.into());
      }
      if !kind.ends_with("/image") || attr(rel, "TargetMode") == Some("External") {
        continue;
      }
      let target = target.strip_prefix("/word/").unwrap_or(target);
      if !target.starts_with("media/") || target.contains("..") {
        continue;
      }
      let ext = target.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
      if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp") {
        continue;
      }
      let Some(bytes) = part(&mut zip, &format!("word/{target}"), budget)? else {
        continue;
      };
      budget -= bytes.len() as u64;
      if dir.is_none() {
        dir = Some(tempfile::tempdir()?)
      }
      let name = format!("{}.{}", fmt.images.len(), ext);
      std::fs::write(dir.as_ref().unwrap().path().join(&name), bytes)?;
      fmt.images.insert(id.into(), name);
    }
  }
  Ok((fmt.document(xml)?, dir))
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::io::{Seek, Write};
  #[test]
  fn sample() {
    let (doc, dir) = read(File::open("examples/ferry.docx").unwrap()).unwrap();
    assert!(dir.is_none());
    assert_eq!(doc.blocks.len(), 6);
    assert!(matches!(doc.blocks[0], Block::Heading { level: 1, .. }));
    assert!(matches!(&doc.blocks[3],Block::Table{head,rows,..} if head.len()==2 && rows.len()==3));
    assert!(
      matches!(&doc.blocks[5],Block::Paragraph(parts) if matches!(parts[0],Inline::Strong(_)))
    );
  }
  #[test]
  fn styles_and_list() {
    let mut f = Format::default();
    f.styles(r#"<styles><style styleId="Rubrik"><name val="heading 2"/></style></styles>"#)
      .unwrap();
    f.numbering(r#"<numbering><abstractNum abstractNumId="7"><lvl ilvl="0"><numFmt val="decimal"/></lvl></abstractNum><num numId="1"><abstractNumId val="7"/></num></numbering>"#).unwrap();
    let item = r#"<p><pPr><numPr><numId val="1"/></numPr></pPr><del><r><t>removed</t></r></del><r><t>A &amp; B</t></r></p>"#;
    let doc=f.document(&format!(r#"<document><body><p><pPr><pStyle val="Rubrik"/></pPr><r><t>Title</t></r></p>{item}{item}</body></document>"#)).unwrap();
    assert!(matches!(doc.blocks[0], Block::Heading { level: 2, .. }));
    assert!(
      matches!(&doc.blocks[2],Block::Paragraph(parts) if matches!(&parts[..],[Inline::Text(m),Inline::Text(t)] if m=="2.  " && t=="A & B"))
    );
  }
  #[test]
  fn embedded_media_and_external_relationships() {
    let mut zip = zip::ZipWriter::new(tempfile::tempfile().unwrap());
    for (name, data) in [
      (
        "word/document.xml",
        r#"<document><body><p><r><drawing><blip embed="pic"/></drawing></r><hyperlink id="unsafe"><r><t>plain</t></r></hyperlink><hyperlink id="safe"><r><t>web</t></r></hyperlink></p></body></document>"#,
      ),
      (
        "word/_rels/document.xml.rels",
        r#"<Relationships><Relationship Id="pic" Target="media/name.png" Type="rel/image"/><Relationship Id="unsafe" Target="file:///tmp/test" Type="rel/hyperlink"/><Relationship Id="safe" Target="https://example.org" Type="rel/hyperlink"/></Relationships>"#,
      ),
      ("word/media/name.png", "image bytes"),
    ] {
      zip
        .start_file(name, zip::write::SimpleFileOptions::default())
        .unwrap();
      zip.write_all(data.as_bytes()).unwrap();
    }
    let mut file = zip.finish().unwrap();
    file.rewind().unwrap();
    let (doc, dir) = read(file).unwrap();
    let dir = dir.unwrap();
    assert!(matches!(&doc.blocks[0],Block::Image{src,..} if src=="0.png"));
    assert_eq!(
      std::fs::read(dir.path().join("0.png")).unwrap(),
      b"image bytes"
    );
    assert!(
      matches!(&doc.blocks[1],Block::Paragraph(parts) if matches!(&parts[..],[Inline::Text(_),Inline::Link{..}]))
    );
  }
  #[test]
  fn malformed() {
    assert!(read(tempfile::tempfile().unwrap()).is_err());
    assert!(Format::default().document("<document/>").is_err());
    assert!(Format::default().document("<document>").is_err());
  }
}
