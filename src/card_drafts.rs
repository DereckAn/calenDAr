//! Question/answer cards drafted by the AI from my notes (#30). Only drafts:
//! the ones I keep are saved by `study::create_cards`.

use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::ai::{Ai, NO_KEY};

/// Most cards in one go.
const MAX_CARDS: usize = 10;
/// Questions already in the topic that the AI is told not to repeat.
const MAX_KNOWN: usize = 100;

#[derive(Debug, PartialEq, Deserialize)]
pub struct Draft {
    pub question: String,
    pub answer: String,
}

const SYSTEM: &str = "You write flashcards for one person who studies with spaced repetition. \
You get a topic, their notes on it (or just the name of what they want to learn), and questions they already have. \
Write up to 10 cards on what matters most; fewer when the notes hold less. \
Rules: one idea per card; the question makes sense alone, without the notes, and has one clear answer; \
ask why, when or how, or for a small example, rather than yes/no or a bare definition; \
keep the question under 25 words and the answer under 40, since both are read on a TV from across the room; \
plain text, no Markdown; write in the language of the notes. \
When there are notes, take the facts from them and correct nothing silently: leave out what looks wrong. \
Don't repeat a question they already have, not even reworded.";

fn schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["cards"],
        "properties": {
            "cards": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["question", "answer"],
                    "properties": {
                        "question": { "type": "string" },
                        "answer": { "type": "string" }
                    }
                }
            }
        }
    })
}

/// Why there can't be any drafts, None when the AI is set up.
pub fn off(ai: Option<&Ai>) -> Option<String> {
    ai.is_none()
        .then(|| format!("AI is off. {NO_KEY} to draft cards."))
}

/// Drafts from `notes`; the error says why there are none.
/// `known` are the topic's questions, newest first.
pub async fn write(
    ai: Option<&Ai>,
    topic: &str,
    notes: &str,
    known: &[String],
) -> Result<Vec<Draft>, String> {
    let Some(ai) = ai else {
        return Err(off(ai).unwrap_or_default());
    };
    let user = json!({
        "topic": topic,
        "notes": notes,
        "existing_questions": &known[..known.len().min(MAX_KNOWN)],
    });
    let answer = ai
        .json(SYSTEM, &user.to_string(), schema())
        .await
        .map_err(|e| format!("No cards: {e}"))?;
    let drafts = check(answer, known)?;
    if drafts.is_empty() {
        return Err("The AI found nothing new to ask about these notes.".into());
    }
    Ok(drafts)
}

/// Drops empty cards and questions that repeat, among them or in the topic.
fn check(answer: Value, known: &[String]) -> Result<Vec<Draft>, String> {
    #[derive(Deserialize)]
    struct Answer {
        cards: Vec<Draft>,
    }
    let a: Answer = serde_json::from_value(answer).map_err(|e| format!("No cards: {e}"))?;
    let mut seen: HashSet<String> = known.iter().map(|q| q.trim().to_lowercase()).collect();
    Ok(a.cards
        .into_iter()
        .map(|c| Draft {
            question: c.question.trim().into(),
            answer: c.answer.trim().into(),
        })
        .filter(|c| !c.question.is_empty() && !c.answer.is_empty())
        .filter(|c| seen.insert(c.question.to_lowercase()))
        .take(MAX_CARDS)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_drops_empty_and_repeated_cards() {
        let card = |q: &str, a: &str| json!({ "question": q, "answer": a });
        let mut cards = vec![
            card(" Why Rc? ", " Many owners. "),
            card("why rc?", "Again."),
            card("What is Copy?", "Known already."),
            card("", "No question."),
            card("No answer?", "  "),
        ];
        let known = ["What is copy? ".to_string()];
        let drafts = check(json!({ "cards": cards }), &known).unwrap();
        assert_eq!(
            drafts,
            [Draft {
                question: "Why Rc?".into(),
                answer: "Many owners.".into()
            }]
        );
        cards.extend((0..20).map(|i| card(&format!("Q{i}"), "A")));
        assert_eq!(check(json!({ "cards": cards }), &[]).unwrap().len(), 10);
        assert!(check(json!({ "oops": 1 }), &[]).is_err());
    }
}
