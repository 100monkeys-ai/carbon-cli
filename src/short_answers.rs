//! Short answers for agents (zaru ITEM-2454). What an agent reads stays in its
//! context, and an agent forgets to ask for less. So this program asks in its
//! place: a call of a tool whose server lists a short answer goes out with the
//! argument `answer` set to `short`, unless the agent asked for the `whole`.
//!
//! Only the server's own list of tools says which tools have one. No tool is
//! named here, and a server that lists none is called as before.

use serde_json::{Value, json};

use crate::mcp::McpError;

/// The argument that says how much a tool answers, and its two words.
const ANSWER: &str = "answer";
const SHORT: &str = "short";
const WHOLE: &str = "whole";

/// The error of a call whose arguments the server does not take.
const INVALID_PARAMS: i64 = -32602;

/// Whether the server lists a short answer for `tool`.
pub fn has_one(tool: &Value) -> bool {
    let words = &tool["inputSchema"]["properties"][ANSWER]["enum"];
    words
        .as_array()
        .is_some_and(|words| words.iter().any(|word| word == SHORT))
}

/// Describes the argument as it works here, where the short answer is what an
/// agent gets without asking.
pub fn described(tool: &mut Value) {
    let takes = tool.pointer_mut("/inputSchema/properties");
    if let Some(takes) = takes.and_then(Value::as_object_mut) {
        let about = "You get the short answer without asking. `whole`: all of it, only when you need what the short one leaves out.";
        takes.insert(
            ANSWER.into(),
            json!({"type": "string", "enum": [SHORT, WHOLE], "description": about}),
        );
    }
}

/// Puts what the agent `sent` about the answer into `arguments`, from which it
/// was taken; one that `wants_all` wants the whole answer.
pub fn keep(tool: &Value, sent: &Value, wants_all: bool, arguments: &mut Value) {
    if !has_one(tool) {
        return;
    }
    if wants_all {
        arguments[ANSWER] = json!(WHOLE);
    } else if !sent[ANSWER].is_null() {
        arguments[ANSWER] = sent[ANSWER].clone();
    }
}

/// Asks for the short answer of `tool` where it has one and `arguments` say
/// nothing about it. True when it did.
pub fn ask(tool: &Value, arguments: &mut Value) -> bool {
    let asks = has_one(tool) && arguments.is_object() && arguments[ANSWER].is_null();
    if asks {
        arguments[ANSWER] = json!(SHORT);
    }
    asks
}

/// Whether the server refused a call because it does not know the argument. It
/// did nothing then: a server looks at the arguments first.
pub fn is_unknown(e: &anyhow::Error) -> bool {
    match e.downcast_ref::<McpError>() {
        Some(McpError::Rpc {
            code: INVALID_PARAMS,
            data: Some(data),
            ..
        }) => !data["fields"][ANSWER].is_null(),
        _ => false,
    }
}

/// The call as the agent made it, after [`ask`] asked.
pub fn take_back(arguments: &mut Value) {
    if let Some(arguments) = arguments.as_object_mut() {
        arguments.remove(ANSWER);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(words: Value) -> Value {
        json!({"name": "a", "inputSchema": {"type": "object", "properties": {"answer": words}}})
    }

    #[test]
    fn only_an_argument_that_lists_the_word_is_a_short_answer() {
        assert!(has_one(&tool(json!({"enum": ["short", "whole"]}))));
        // Such as a tool that takes a person's or an agent's answer to something.
        assert!(!has_one(&tool(json!({"enum": ["ack", "declined"]}))));
        assert!(!has_one(&tool(json!({"type": "string"}))));
        assert!(!has_one(&json!({"name": "a"})));
    }

    #[test]
    fn what_the_agent_said_stands() {
        let tool = tool(json!({"enum": ["short", "whole"]}));
        let mut arguments = json!({"answer": "whole"});
        assert!(!ask(&tool, &mut arguments));
        assert_eq!(arguments, json!({"answer": "whole"}));
        let mut arguments = json!({});
        assert!(ask(&tool, &mut arguments));
        assert_eq!(arguments, json!({"answer": "short"}));
        take_back(&mut arguments);
        assert_eq!(arguments, json!({}));
    }
}
