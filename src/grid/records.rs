//! Streaming delimiter reader. Each row owns one decoded string and a compact
//! index of cell boundaries, avoiding an allocation for every field.
use std::io::BufRead;

#[derive(Default, Debug)]
pub struct Row {
  pub number: usize,
  text: String,
  ends: Vec<usize>,
}
impl Row {
  pub fn len(&self) -> usize {
    self.ends.len()
  }
  pub fn get(&self, column: usize) -> &str {
    let Some(&end) = self.ends.get(column) else {
      return "";
    };
    let start = if column == 0 {
      0
    } else {
      self.ends[column - 1]
    };
    &self.text[start..end]
  }
  pub fn fields(&self) -> impl Iterator<Item = &str> {
    (0..self.len()).map(|i| self.get(i))
  }
}

pub struct Records<R> {
  input: R,
  sep: u8,
  line: String,
  number: usize,
}
impl<R: BufRead> Records<R> {
  pub fn new(input: R, sep: u8) -> Self {
    Self {
      input,
      sep,
      line: String::new(),
      number: 0,
    }
  }
  pub fn read(&mut self) -> Result<Option<Row>, String> {
    self.number += 1;
    self
      .record()
      .map_err(|e| format!("record {}: {}", self.number, e))
  }
  fn record(&mut self) -> Result<Option<Row>, String> {
    let mut row = Row {
      number: self.number,
      ..Row::default()
    };
    let mut quoted = false;
    loop {
      self.line.clear();
      if self
        .input
        .read_line(&mut self.line)
        .map_err(|e| e.to_string())?
        == 0
      {
        return if quoted {
          Err("unterminated quoted field".into())
        } else {
          Ok(None)
        };
      }
      let mut line = self.line.as_str();
      if self.number == 1 && !quoted {
        line = line.strip_prefix('\u{feff}').unwrap_or(line)
      }
      // Only slice at ASCII delimiters. Inside quotes, preserve even CRLF.
      loop {
        if quoted || line.starts_with('"') {
          if !quoted {
            line = &line[1..]
          }
          quoted = true;
          loop {
            let Some(i) = line.find('"') else {
              row.text.push_str(line);
              break;
            };
            row.text.push_str(&line[..i]);
            line = &line[i + 1..];
            if let Some(rest) = line.strip_prefix('"') {
              row.text.push('"');
              line = rest
            } else {
              quoted = false;
              break;
            }
          }
          if quoted {
            break;
          }
        } else {
          let i = line
            .bytes()
            .position(|b| matches!(b, b'"' | b'\r' | b'\n') || b == self.sep)
            .unwrap_or(line.len());
          row.text.push_str(&line[..i]);
          line = &line[i..];
        }
        row.ends.push(row.text.len());
        if matches!(line, "" | "\n" | "\r\n" | "\r") {
          return Ok(Some(row));
        }
        if line.as_bytes()[0] != self.sep {
          return Err("unexpected quote or text after closing quote".into());
        }
        line = &line[1..];
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  #[test]
  fn exact_values() {
    let mut r = Records::new(
      "\u{feff}0012,\"Å, Ä\",\"a\"\"b\r\nc\",\r\n,\nlast".as_bytes(),
      b',',
    );
    assert_eq!(
      r.read().unwrap().unwrap().fields().collect::<Vec<_>>(),
      ["0012", "Å, Ä", "a\"b\r\nc", ""]
    );
    assert_eq!(r.read().unwrap().unwrap().len(), 2);
    assert_eq!(r.read().unwrap().unwrap().get(0), "last");
    assert!(r.read().unwrap().is_none());
  }
  #[test]
  fn tsv_and_errors() {
    let mut r = Records::new(&b"a\t\"b\tc\"\n\"x\"z"[..], b'\t');
    assert_eq!(r.read().unwrap().unwrap().get(1), "b\tc");
    assert!(r.read().unwrap_err().contains("record 2"));
    for bad in ["\"open", "a\"b", "\"a\" b"] {
      assert!(Records::new(bad.as_bytes(), b',').read().is_err());
    }
  }
}
