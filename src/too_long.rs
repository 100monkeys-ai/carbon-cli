//! An answer that is too long to hand to a harness.
//!
//! A message to a harness is one line on stdout. Claude Code reads at most 16 MB
//! of one line and then ends the connection. Every agent of the harness works
//! through that one connection, so one long answer cost all of them their calls
//! under way, their sessions and their copies of code. So a message that is too
//! long is never written. The call it answers gets a sentence in its place.

use serde_json::{Value, json};

/// The most bytes in a message: half of what Claude Code takes.
pub const MOST: usize = 8 * MIB;

const MIB: usize = 1024 * 1024;

/// What stands beside a long text in an answer, such as a notice, still reaches
/// the agent: this many pieces, the last ones, each of at most so many bytes.
const BESIDE: usize = 16;
const SHORT: usize = 64 * 1024;

/// The JSON-RPC error for an answer that is no tool's and is too long.
const INTERNAL_ERROR: i64 = -32603;

fn sentence(length: usize) -> String {
    format!(
        "The answer to this call is too long and was not passed on: {} MB, where at most {} MB are. A harness ends the connection of all its agents over a longer one. The server did answer. So if this call changes something, that may be done: look before you make it again. If it only reads, ask for less at once, where the tool has an argument for that.",
        length.div_ceil(MIB),
        MOST / MIB,
    )
}

/// The JSON-RPC `message` as the line to write, and whether it is whole. One
/// that is too long is replaced by an answer to the same request that says so.
pub fn line(message: &Value) -> (String, bool) {
    let line = message.to_string();
    if line.len() <= MOST {
        return (line, true);
    }
    let said = sentence(line.len());
    let mut instead = json!({"jsonrpc": "2.0", "id": message["id"]});
    let Some(content) = message["result"]["content"].as_array() else {
        instead["error"] = json!({"code": INTERNAL_ERROR, "message": said});
        return (instead.to_string(), false);
    };
    let is_short = |piece: &&Value| piece.to_string().len() <= SHORT;
    let mut beside: Vec<&Value> = content.iter().rev().filter(is_short).take(BESIDE).collect();
    beside.reverse();
    let mut pieces = vec![json!({"type": "text", "text": said})];
    pieces.extend(beside.into_iter().cloned());
    instead["result"] = json!({"content": pieces, "isError": true});
    // The newest revision of the protocol asks for it in each result.
    let kind = &message["result"]["resultType"];
    if !kind.is_null() {
        instead["result"]["resultType"] = kind.clone();
    }
    (instead.to_string(), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> Value {
        json!({"type": "text", "text": text})
    }

    fn read(line: &str) -> Value {
        serde_json::from_str(line).unwrap()
    }

    #[test]
    fn the_longest_line_is_passed_on_as_it_is_and_one_byte_more_is_not() {
        let of = |n: usize| json!({"id": 1, "result": {"content": [text(&"x".repeat(n))]}});
        let frame = of(0).to_string().len();
        let longest = of(MOST - frame);
        assert_eq!(line(&longest), (longest.to_string(), true));
        let (cut, is_whole) = line(&of(MOST - frame + 1));
        assert!(!is_whole && cut.len() < SHORT, "{}", cut.len());
        // Counted as it is written: here each character takes two bytes.
        let quotes = json!({"id": 1, "result": {"content": [text(&"\"".repeat(MOST / 2))]}});
        assert!(!line(&quotes).1);
    }

    #[test]
    fn the_call_is_told_and_keeps_what_stood_beside_the_long_text() {
        let long = "x".repeat(MOST);
        let message = json!({"jsonrpc": "2.0", "id": "a", "result": {
            "content": [text(&long), text("NOTE-1"), text("NOTE-2")],
            "structuredContent": {"text": long}, "resultType": "complete"}});
        let told = read(&line(&message).0);
        assert_eq!(told["id"], "a");
        let result = &told["result"];
        assert_eq!(result["isError"], true);
        assert_eq!(result["resultType"], "complete");
        assert!(result.get("structuredContent").is_none());
        let said = result["content"][0]["text"].as_str().unwrap();
        assert!(
            said.contains("too long") && said.contains("17 MB"),
            "{said}"
        );
        let content = result["content"].as_array().unwrap();
        assert_eq!(content[1..], [text("NOTE-1"), text("NOTE-2")]);
    }

    #[test]
    fn many_pieces_are_not_too_long_together_either() {
        let piece = text(&"x".repeat(SHORT - 100));
        let message = json!({"id": 1, "result": {"content": vec![piece; 200]}});
        let (cut, is_whole) = line(&message);
        assert!(!is_whole && cut.len() < MOST, "{}", cut.len());
    }

    #[test]
    fn an_answer_that_is_no_tools_becomes_an_error() {
        let message = json!({"id": 7, "result": {"tools": ["x".repeat(MOST)]}});
        let told = read(&line(&message).0);
        assert_eq!(told["id"], 7);
        assert_eq!(told["error"]["code"], INTERNAL_ERROR);
        assert!(told.get("result").is_none());
    }
}
