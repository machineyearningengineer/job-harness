//! What the owner typed in the desktop chat, relayed by the owner login (never by the
//! agent), and whether it asks for a gated action plainly enough to run without a
//! click. The rules are words, not judgement: an intent word for the action, no word
//! that holds it back, and every recipient named in the message. Anything less waits
//! for a click, with the reason.
use std::time::{Duration, Instant};

/// How long a typed message can authorize an action.
pub const SAID_LIFE: Duration = Duration::from_secs(10 * 60);
pub const MAX_SAID: usize = 50;

pub struct Said {
    pub session: String,
    pub text: String,
    pub at: Instant,
}

/// Mail providers whose domain names nobody in particular.
const PROVIDERS: &[&str] = &[
    "gmail",
    "googlemail",
    "outlook",
    "hotmail",
    "live",
    "msn",
    "yahoo",
    "icloud",
    "me",
    "mac",
    "proton",
    "protonmail",
    "pm",
    "aol",
    "gmx",
    "mail",
    "yandex",
    "zoho",
    "fastmail",
];
/// Words that hold an action back, whatever else the message says.
const HOLD: &[&str] = &[
    "dont", "not", "no", "never", "wait", "hold", "later", "draft", "without", "unless", "should",
    "whether", "if", "shall", "would",
];

/// Event-title words too common to tell one invitation from another.
pub const GENERIC: &[&str] = &[
    "call",
    "chat",
    "meeting",
    "interview",
    "invitation",
    "invite",
    "sync",
    "intro",
    "with",
    "from",
    "event",
    "session",
    "round",
    "screen",
    "minutes",
    "update",
];

/// A short quote of the message for the audit and the agent's answer.
pub fn excerpt(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(120) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

/// Words before an intent word that make it a noun.
const NOUN_BEFORE: &[&str] = &[
    "the", "a", "an", "this", "that", "these", "those", "my", "your", "his", "her", "their", "our",
    "its", "whose", "which", "what", "no", "any", "every", "each", "last", "latest",
];

/// The message's words, lower case.
pub fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .replace('’', "'")
        .split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether the message asks for this kind of action, plainly.
pub fn intent(action: &str, response: &str, words: &[String]) -> Result<(), String> {
    // Any "n't" too: don't, shouldn't, isn't.
    if let Some(word) = words
        .iter()
        .find(|w| HOLD.contains(&w.as_str()) || w.ends_with("n't"))
    {
        return Err(format!("your message says \"{word}\""));
    }
    let (asked, what): (&[&str], &str) = match (action, response) {
        ("gmail.send", _) => (&["send", "reply", "respond", "email"], "send or reply"),
        ("calendar.respond", "accepted") => (&["accept", "rsvp", "confirm"], "accept"),
        ("calendar.respond", "declined") => (&["decline", "reject"], "decline"),
        ("calendar.respond", _) => (&["tentative", "maybe"], "answer maybe"),
        _ => (&["book", "schedule", "create", "invite", "add"], "book"),
    };
    // A verb, not a noun: "the email from Jane" or "her reply" asks for nothing.
    let verb = |at: usize| at == 0 || !NOUN_BEFORE.contains(&words[at - 1].as_str());
    if (0..words.len()).any(|at| asked.contains(&words[at].as_str()) && verb(at)) {
        Ok(())
    } else {
        Err(format!("your message did not ask to {what}"))
    }
}

/// The address in `Name <address>` or a bare address, lower case.
pub fn address(who: &str) -> String {
    let who = who.trim();
    who.rsplit_once('<')
        .and_then(|(_, rest)| rest.split_once('>'))
        .map_or(who, |(address, _)| address)
        .trim()
        .to_lowercase()
}

/// Whether the message names this exact address, as a whole: "bob@x.com" does not name
/// "ob@x.com" or "bob@x.com.evil.example".
pub fn names_address(text: &str, who: &str) -> bool {
    let address = address(who);
    let part = |c: char| c.is_alphanumeric() || "@.+-_%'".contains(c);
    !address.is_empty()
        && text
            .to_lowercase()
            .split(|c: char| !part(c))
            .any(|word| word.trim_end_matches(['.', '\'']) == address)
}

/// Whether the message names this person: their address, a word of their name, or
/// their organization's domain (not a mail provider's).
pub fn names_person(text: &str, words: &[String], who: &str) -> bool {
    if names_address(text, who) {
        return true;
    }
    let address = address(who);
    let name = who.rsplit_once('<').map_or("", |(name, _)| name);
    let mut names: Vec<String> = name
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| w.chars().count() >= 3)
        .map(str::to_lowercase)
        .collect();
    if let Some((_, domain)) = address.split_once('@') {
        let labels: Vec<&str> = domain.split('.').collect();
        if let Some(org) = labels.len().checked_sub(2).map(|at| labels[at])
            && org.len() >= 3
            && !PROVIDERS.contains(&org)
        {
            names.push(org.to_owned());
        }
    }
    names.iter().any(|name| words.contains(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intent_needs_its_word_and_nothing_holding_it_back() {
        let ok = |text: &str| intent("gmail.send", "", &words(text)).is_ok();
        assert!(ok("Send Jane a thank-you note"));
        assert!(ok("yes, reply to her"));
        assert!(!ok("summarise my unread mail"));
        assert!(!ok("don't send it yet"));
        assert!(!ok("draft a reply to Jane"));
        assert!(!ok("should I email jane@acme.com?"));
        assert!(!ok("no need to send jane@acme.com anything"));
        assert!(!ok("you shouldn't send that"));
        assert!(!ok("you shouldn’t send that"));
        assert!(!ok("what does the email from jane@acme.com say"));
        assert!(!ok("summarise her reply"));
        assert!(ok("email jane@acme.com saying hi"));
        assert!(
            intent(
                "calendar.respond",
                "accepted",
                &words("accept the Acme interview")
            )
            .is_ok()
        );
        assert!(
            intent(
                "calendar.respond",
                "declined",
                &words("accept the Acme interview")
            )
            .is_err()
        );
        assert!(
            intent(
                "calendar.createEvent",
                "",
                &words("book a call with bob@acme.com")
            )
            .is_ok()
        );
    }

    #[test]
    fn people_are_named_by_address_name_or_company() {
        let text = "Reply to Jane at Acme and cc bob@example.com";
        let w = words(text);
        assert!(names_address(text, "Bob <BOB@example.com>"));
        assert!(!names_address(text, "eve@example.com"));
        assert!(!names_address(text, "ob@example.com"));
        assert!(!names_address(
            "cc bob@example.com.evil.example",
            "bob@example.com"
        ));
        assert!(names_address("email bob@example.com.", "bob@example.com"));
        assert!(names_person(text, &w, "Jane Doe <jd@x.example>"));
        assert!(names_person(text, &w, "Recruiting <talent@acme.com>"));
        // A mail provider's domain names nobody.
        assert!(!names_person(
            "reply to gmail",
            &words("reply to gmail"),
            "eve@gmail.com"
        ));
        assert!(!names_person(text, &w, "Eve <eve@evil.example>"));
    }
}
