// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, Row, params};
use sha2::{Digest, Sha256};

use crate::content::{Answer, Identifier, MAX_POLL_OPTIONS, Poll};
use crate::database::{Contact, query_all};
use crate::{Error, PollOption, PollResult, Reaction, Result, groups, now};

// A fixed list, because any other text could pretend to be a message.
pub const REACTIONS: [&str; 40] = [
    "👍", "👎", "❤️", "😂", "😮", "😢", "😡", "🙏", "🎉", "🔥", "👏", "💯", "✅", "❌",
    "❓", "👀", "😀", "😅", "😉", "😊", "😍", "😘", "😎", "🤔", "😐", "🙄", "😴", "😭",
    "😱", "🤯", "🥳", "🤗", "🤝", "💪", "👋", "👌", "✌️", "🤞", "☕", "🚀",
];

const MAX_EARLY_RESPONSES: i64 = 64;

#[derive(Eq, Hash, PartialEq)]
pub struct Target {
    pub author: Vec<u8>,
    pub message: Identifier,
}

pub struct Response {
    name: Option<String>,
    answer: Answer,
}

pub fn is_valid(answer: &Answer) -> bool {
    match answer {
        Answer::Reaction(None) => true,
        Answer::Reaction(Some(emoji)) => REACTIONS.contains(&emoji.as_str()),
        Answer::Votes { options, .. } => {
            options.len() <= MAX_POLL_OPTIONS
                && options.iter().all(|vote| *vote < MAX_POLL_OPTIONS as u32)
        }
    }
}

pub fn target(connection: &Connection, message: i64) -> Result<(i64, Target)> {
    let statement = "SELECT conversation, author, identifier FROM messages
         WHERE id = ? AND notice IS NULL";
    let found = connection.query_row(statement, [message], |row| {
        let target = Target {
            author: row.get(1)?,
            message: row.get(2)?,
        };
        Ok((row.get(0)?, target))
    });
    found.optional()?.ok_or(Error::UnknownConversation)
}

pub fn vote(connection: &Connection, message: i64, options: Vec<u32>) -> Result<Answer> {
    let statement = "SELECT text, poll FROM messages WHERE id = ? AND poll NOT NULL";
    let read = |row: &Row| Ok((row.get(0)?, row.get(1)?));
    let (text, poll): (String, String) = connection
        .query_row(statement, [message], read)
        .optional()?
        .ok_or(Error::InvalidMessage)?;
    let poll = serde_json::from_str(&poll).map_err(|_| Error::Storage)?;
    Ok(Answer::Votes {
        poll: digest(&text, &poll),
        options,
    })
}

fn digest(question: &str, poll: &Poll) -> [u8; 32] {
    let bytes = postcard::to_stdvec(&(question, poll)).expect("texts can be encoded");
    Sha256::digest(bytes).into()
}

fn count_early(connection: &Connection, conversation: i64, person: &[u8]) -> Result<i64> {
    let statement = "SELECT count(*) FROM responses WHERE conversation = ? AND person = ?
         AND NOT EXISTS (SELECT 1 FROM messages
          WHERE messages.conversation = responses.conversation
          AND messages.author = responses.author AND identifier = message)";
    Ok(connection
        .query_row(statement, params![conversation, person], |row| row.get(0))?)
}

pub fn store(
    connection: &Connection,
    conversation: i64,
    target: &Target,
    sender: Option<&Contact>,
    answer: &Answer,
    sent_at: i64,
) -> Result<()> {
    // All devices of a person share one answer.
    let person = match sender {
        Some(sender) => groups::person_of(connection, conversation, sender)?,
        None => Vec::new(),
    };
    if count_early(connection, conversation, &person)? >= MAX_EARLY_RESPONSES {
        return Ok(());
    }
    let name = sender
        .map(|sender| groups::name_of(connection, conversation, sender))
        .transpose()?;
    connection.execute(
        "INSERT INTO responses (conversation, author, message, person, is_vote, name,
         answer, sent_at, received_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT DO UPDATE SET name = excluded.name, answer = excluded.answer,
         sent_at = excluded.sent_at WHERE excluded.sent_at >= sent_at",
        params![
            conversation,
            target.author,
            target.message,
            person,
            matches!(answer, Answer::Votes { .. }),
            name,
            serde_json::to_string(answer).map_err(|_| Error::Storage)?,
            sent_at,
            now(),
        ],
    )?;
    Ok(())
}

pub fn all(
    connection: &Connection,
    conversation: i64,
) -> Result<HashMap<Target, Vec<Response>>> {
    let statement = "SELECT author, message, responses.name, answer
         FROM responses JOIN messages USING (conversation, author)
         WHERE conversation = ? AND identifier = message ORDER BY received_at";
    let rows = query_all(connection, statement, [conversation], |row| {
        let target = Target {
            author: row.get(0)?,
            message: row.get(1)?,
        };
        Ok((target, row.get(2)?, row.get::<_, String>(3)?))
    })?;

    let mut responses: HashMap<_, Vec<_>> = HashMap::new();
    for (target, name, answer) in rows {
        let answer = serde_json::from_str(&answer).map_err(|_| Error::Storage)?;
        let response = Response { name, answer };
        responses.entry(target).or_default().push(response);
    }
    Ok(responses)
}

pub fn reactions(responses: &[Response]) -> Vec<Reaction> {
    let mut reactions: Vec<Reaction> = Vec::new();
    for Response { name, answer } in responses {
        let Answer::Reaction(Some(emoji)) = answer else {
            continue;
        };
        let known = reactions.iter().position(|known| known.emoji == *emoji);
        let index = known.unwrap_or_else(|| {
            reactions.push(Reaction {
                emoji: emoji.clone(),
                names: Vec::new(),
                is_own: false,
            });
            reactions.len() - 1
        });
        match name {
            Some(name) => reactions[index].names.push(name.clone()),
            None => reactions[index].is_own = true,
        }
    }
    reactions
}

pub fn count(question: &str, poll: Poll, responses: &[Response]) -> PollResult {
    let asked = digest(question, &poll);
    let mut options: Vec<PollOption> = poll
        .options
        .into_iter()
        .map(|text| PollOption {
            text,
            voters: Vec::new(),
            is_chosen: false,
        })
        .collect();
    for Response { name, answer } in responses {
        let Answer::Votes {
            poll: answered,
            options: votes,
        } = answer
        else {
            continue;
        };
        if *answered != asked {
            continue;
        }
        let limit = if poll.allows_several { votes.len() } else { 1 };
        for (index, option) in (0..).zip(&mut options) {
            if !votes.iter().take(limit).any(|vote| *vote == index) {
                continue;
            }
            match name {
                Some(name) => option.voters.push(name.clone()),
                None => option.is_chosen = true,
            }
        }
    }
    PollResult {
        allows_several: poll.allows_several,
        options,
    }
}
