//! A long answer in parts (carbon-scm spec R13.30; Carbon Forge ADR-0249 D3).
//!
//! Codex cuts the middle out of a long answer before the agent sees it, and
//! tells nobody. So the answer is given in parts it passes on whole, one call
//! each. In the middle of each part, where Codex would cut, stands a random
//! code. The agent gives it back, and only then does the part count as read and
//! is the next one given.
//!
//! A code that comes back shows that the agent saw the place where it stood,
//! not that it read every word. An agent that has one script print two parts
//! can still lose text between their codes; each part asks it not to.
//!
//! Grok cuts a long answer too, at a smaller size.

use serde_json::Value;

/// The most bytes in a part, counted as JSON writes them: a harness may hand
/// an answer on in that form, in which a quote or a line's end is two.
pub const LIMIT: usize = 35_000;

/// The same for Grok, which by default passes on 20,000 bytes.
pub const GROK_LIMIT: usize = 19_000;

/// What the words around the text and its code may take of that.
const FRAME: usize = 2_000;

/// How far before the last possible place a cut may be made to fall between
/// two words.
const NEAR: usize = 200;

/// What codes are made of: nothing that looks like something else, and no
/// vowels, so that none is a word.
const LETTERS: &[u8] = b"BCDFGHJKMNPQRTVWXZ2346789";

fn code() -> Result<String, getrandom::Error> {
    let mut random = [0u8; 8];
    getrandom::getrandom(&mut random)?;
    let letter = |b: &u8| char::from(LETTERS[usize::from(*b) % LETTERS.len()]);
    let mut code: String = random.iter().map(letter).collect();
    code.insert(4, '-');
    Ok(code)
}

/// How many bytes `text` takes inside a JSON text.
fn size(text: &str) -> usize {
    let one = |c: char| match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        c if c < ' ' => 6,
        c => c.len_utf8(),
    };
    text.chars().map(one).sum()
}

/// The bytes at the start of `text` that must stay together: one character, or
/// what JSON writes for one with a backslash.
fn unit(text: &str) -> usize {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return 0;
    };
    if first != '\\' {
        return first.len_utf8();
    }
    // `\uD83E\uDD80` is one character: the second half means nothing alone.
    let half = |at: usize, of: [&str; 4]| {
        let hex = text.get(at..at + 6).and_then(|t| t.strip_prefix("\\u"));
        let hex = hex.map(str::to_ascii_lowercase);
        hex.is_some_and(|hex| of.iter().any(|start| hex.starts_with(start)))
    };
    match chars.next() {
        Some('u') if half(0, ["d8", "d9", "da", "db"]) && half(6, ["dc", "dd", "de", "df"]) => 12,
        Some('u') if text.get(2..6).is_some() => 6,
        Some(other) => 1 + other.len_utf8(),
        None => 1,
    }
}

/// Where to cut `text` so that what stands before takes at most `most` bytes in
/// JSON: between two words where that is near, and never inside a [`unit`].
fn cut(text: &str, most: usize) -> usize {
    let (mut at, mut taken) = (0, 0);
    let mut between = (0, 0);
    while at < text.len() {
        let next = &text[at..at + unit(&text[at..])];
        if taken + size(next) > most {
            break;
        }
        at += next.len();
        taken += size(next);
        if [" ", "\n", "\\n"].contains(&next) {
            between = (at, taken);
        }
    }
    if at < text.len() && between.0 > 0 && taken - between.1 <= NEAR {
        return between.0;
    }
    at
}

/// `text` in pieces of at most `most` bytes in JSON.
fn pieces(text: &str, most: usize) -> Vec<&str> {
    let (mut pieces, mut rest) = (Vec::new(), text);
    while size(rest) > most {
        // Always one unit, so that this ends.
        let at = cut(rest, most).max(unit(rest));
        let (piece, after) = rest.split_at(at);
        pieces.push(piece);
        rest = after;
    }
    pieces.push(rest);
    pieces
}

/// All a tool's answer says, as one text.
pub fn text_of(answer: &Value) -> String {
    let content = answer["content"].as_array().map_or(&[][..], Vec::as_slice);
    let said = |item: &Value| match item["text"].as_str() {
        Some(text) => text.to_string(),
        None => item.to_string(),
    };
    if content.is_empty() && !answer["structuredContent"].is_null() {
        return answer["structuredContent"].to_string();
    }
    content.iter().map(said).collect::<Vec<_>>().join("\n")
}

/// A part: what the agent gets, and the code in the middle of it.
struct Part {
    text: String,
    code: String,
}

impl Part {
    /// Part `n` of `all` of what the tool `first` answers.
    fn new(first: &str, n: usize, all: usize, piece: &str) -> Result<Self, getrandom::Error> {
        let code = code()?;
        let next = if n < all {
            format!(
                "To get part {}, call `{first}` again with `part` set to {}, `code` set to the code of this part, and all else as before.",
                n + 1,
                n + 1
            )
        } else {
            format!(
                "This is the last part. To finish, call `{first}` again with `code` set to the code of this part, without `part`, and all else as before."
            )
        };
        let start = format!(
            "Part {n} of {all} of what `{first}` answers. Read every part: until you have, your other calls are refused. The code of this part stands on a line of its own in the middle of it, and is not of the text. Print one part at a time: of two together, the middle may be cut out. {next}\n\n"
        );
        let end = format!("\n\nEnd of part {n} of {all}. {next}");
        let middle = (size(&start) + size(piece) + size(&end)) / 2;
        let (before, after) = piece.split_at(cut(piece, middle.saturating_sub(size(&start))));
        let text = format!("{start}{before}\n[The code of part {n} is {code}.]\n{after}{end}");
        Ok(Self { text, code })
    }
}

/// An answer in parts, and how far an agent has read it.
pub struct Parts {
    first: String,
    parts: Vec<Part>,
    /// How many were given. They are given in order.
    given: usize,
    /// How many have been read: those whose code came back.
    read: usize,
}

impl Parts {
    /// The parts of `text`, which the tool `first` answered, with new codes.
    pub fn new(first: &str, text: &str) -> Result<Self, getrandom::Error> {
        Self::of(first, text, LIMIT)
    }

    /// The same, with at most `most` bytes in a part.
    pub fn of(first: &str, text: &str, most: usize) -> Result<Self, getrandom::Error> {
        let pieces = pieces(text, most - FRAME);
        let all = pieces.len();
        let part = |(at, piece): (usize, &&str)| Part::new(first, at + 1, all, piece);
        Ok(Self {
            first: first.into(),
            parts: pieces
                .iter()
                .enumerate()
                .map(part)
                .collect::<Result<_, _>>()?,
            given: 0,
            read: 0,
        })
    }

    pub fn are_read(&self) -> bool {
        self.read == self.parts.len()
    }

    /// The part whose code has to come back next.
    pub fn waits_for(&self) -> usize {
        self.read + 1
    }

    /// What the agent gets for `code`, or for asking for `part`: a part, or
    /// that it has read them all. A refusal says what to do instead.
    pub fn step(&mut self, part: Option<usize>, code: Option<&str>) -> Result<String, String> {
        let (first, all) = (&self.first, self.parts.len());
        let mut next = 1;
        if let Some(code) = code {
            let given = &self.parts[..self.given];
            let Some(at) = given.iter().position(|part| part.code == code) else {
                return Err(format!(
                    "Refused: this is not the code of a part you were given, so call `{first}` with `part` set to {} and without `code` to see that part again.",
                    self.given.max(1)
                ));
            };
            if at == self.read {
                self.read += 1;
            }
            if at + 1 == all {
                return Ok(format!(
                    "You have read all {all} parts of what `{first}` answers. Your other calls are no longer held for it."
                ));
            }
            next = at + 2;
        }
        let next = part.unwrap_or(next);
        if next == 0 || next > all {
            return Err(format!(
                "Refused: there is no part {next}, only parts 1 to {all}."
            ));
        }
        if next > self.read + 1 {
            return Err(format!(
                "Refused: part {next} is given for the code of part {}, so call `{first}` with `code` set to the code in the middle of part {}.",
                next - 1,
                self.waits_for()
            ));
        }
        self.given = self.given.max(next);
        Ok(self.parts[next - 1].text.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sizes_are_those_of_json() {
        for text in [
            "plain",
            "\"q\" \\ \n\r\t\u{8}\u{c}",
            "\u{1}\u{1f}\u{7f}",
            "ü漢🦀",
        ] {
            assert_eq!(size(text), json!(text).to_string().len() - 2, "{text:?}");
        }
    }

    #[test]
    fn no_cut_falls_inside_a_character_or_an_escape() {
        let text = r#"ü漢🦀\\\"\n\u00e9\ud83e\udd80\uD83E\uDD80x\\u12"#;
        let units = [
            "ü",
            "漢",
            "🦀",
            r"\\",
            r#"\""#,
            r"\n",
            r"\u00e9",
            r"\ud83e\udd80",
            r"\uD83E\uDD80",
            "x",
            r"\\",
            "u",
            "1",
            "2",
        ];
        let mut rest = text;
        for want in units {
            let (found, after) = rest.split_at(unit(rest));
            assert_eq!(found, want);
            rest = after;
        }
        assert_eq!(rest, "");

        let ends: Vec<usize> = units
            .iter()
            .scan(0, |at, unit| {
                *at += unit.len();
                Some(*at)
            })
            .collect();
        for most in 0..=size(text) {
            let at = cut(text, most);
            assert!(at == 0 || ends.contains(&at), "{most}: {at}");
            assert!(size(&text[..at]) <= most, "{most}: {at}");
        }
        // An odd end, as in a text that is no JSON.
        for (text, one) in [("\\", 1), ("\\u12", 2), ("\\ü", 3), ("", 0)] {
            assert_eq!(unit(text), one, "{text:?}");
        }
    }

    #[test]
    fn the_pieces_are_the_text_and_none_is_too_long() {
        let words = "some words with \"quotes\" and\nlines ".repeat(200);
        for text in [
            words.as_str(),
            &"🦀".repeat(500),
            &"\\".repeat(999),
            "",
            "x",
        ] {
            for most in [30, 100, 1000] {
                let pieces = pieces(text, most);
                assert_eq!(pieces.concat(), text);
                assert!(pieces.iter().all(|p| size(p) <= most), "{most}");
            }
        }
        // Between two words where it can be.
        assert!(pieces(&words, 1000)[0].ends_with([' ', '\n']));
    }

    #[test]
    fn a_part_is_never_longer_than_what_is_passed_on() {
        for text in [
            "\"".repeat(100_000),
            "漢".repeat(50_000),
            "\n".repeat(LIMIT),
        ] {
            let mut parts = Parts::new("rules.read", &text).unwrap();
            assert!(parts.parts.len() > 2);
            let mut code = None;
            for n in 1..=parts.parts.len() {
                let part = parts.step(None, code.as_deref()).unwrap();
                assert!(size(&part) <= LIMIT, "{}", size(&part));
                assert!(part.starts_with(&format!("Part {n} of ")), "{part}");
                code = Some(parts.parts[n - 1].code.clone());
                assert!(!parts.are_read());
            }
            assert!(parts.step(None, code.as_deref()).is_ok());
            assert!(parts.are_read());
        }
    }

    #[test]
    fn a_short_answer_is_one_part_and_has_a_code_too() {
        let mut parts = Parts::new("rules.read", "Be kind.").unwrap();
        assert!(parts.step(None, None).unwrap().contains("Part 1 of 1"));
        assert!(!parts.are_read());
        let code = parts.parts[0].code.clone();
        assert!(
            parts
                .step(None, Some(&code))
                .unwrap()
                .contains("all 1 parts")
        );
        assert!(parts.are_read());
    }

    #[test]
    fn all_an_answer_says_is_in_its_text() {
        let answer = json!({"content": [
            {"type": "text", "text": "a"},
            {"data": "b"},
            {"type": "text", "text": "c"},
        ]});
        assert_eq!(text_of(&answer), "a\n{\"data\":\"b\"}\nc");
        let structured = json!({"structuredContent": {"d": 1}});
        assert_eq!(text_of(&structured), "{\"d\":1}");
    }
}
