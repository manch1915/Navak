//! `navak requests`, `navak request-input` and `navak answer`: requests of
//! agents for the user, for checking the protocol by hand.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::process::ExitCode;

use anyhow::Context as _;
use navak_core::request::{
    PendingRequest, QuestionAnswer, RequestAnswer, RequestDecision, RequestId, RequestKind,
};
use navak_ipc::Client;

use crate::args::{AnswerArgs, RequestInputArgs, RequestsArgs};
use crate::commands::{print_json, resolve};
use crate::format::short_id;

/// Characters of a tool input shown per request.
const INPUT_SHOWN: usize = 200;

/// `navak requests [<session>]`.
pub(crate) async fn list(client: &Client, args: RequestsArgs) -> anyhow::Result<ExitCode> {
    let session = match &args.id {
        Some(id) => Some(resolve(client, id).await?.id),
        None => None,
    };
    let requests = client.requests(session).await?;
    if args.json {
        print_json(&requests)?;
    } else {
        print!("{}", render(&requests));
    }
    Ok(ExitCode::SUCCESS)
}

fn render(requests: &[PendingRequest]) -> String {
    if requests.is_empty() {
        return "no request waits for an answer\n".to_owned();
    }
    let mut out = String::new();
    for request in requests {
        let kind = match request.kind {
            RequestKind::Permission => "permission",
            RequestKind::Question => "question",
            RequestKind::Plan => "plan",
            RequestKind::Other => "request",
        };
        let _ = writeln!(
            out,
            "{}  {}  {kind}  {}",
            request.id,
            short_id(&request.session_id),
            request
                .display_name
                .as_deref()
                .unwrap_or(&request.tool_name)
        );
        if let Some(description) = &request.description {
            let _ = writeln!(out, "  {description}");
        }
        let input = if request.input.is_null() {
            format!(
                "({} bytes, too large to show here; see `navak request-input`)",
                request.input_bytes
            )
        } else {
            let text = request.input.to_string();
            match text.char_indices().nth(INPUT_SHOWN) {
                Some((end, _)) => format!("{}…", &text[..end]),
                None => text,
            }
        };
        let _ = writeln!(out, "  input: {input}");
        for (index, suggestion) in request.suggestions.iter().enumerate() {
            let label = if suggestion.label.is_empty() {
                suggestion.raw.to_string()
            } else {
                format!("{} ({:?})", suggestion.label, suggestion.scope)
            };
            let _ = writeln!(out, "  suggestion {index}: {label}");
        }
        if !request.allowed_decisions.is_empty() {
            let words: Vec<&str> = request
                .allowed_decisions
                .iter()
                .map(|decision| decision.as_str())
                .collect();
            let _ = writeln!(out, "  decisions: {}", words.join(", "));
        }
    }
    out
}

/// `navak request-input <request>`: the whole input, as JSON.
pub(crate) async fn input(client: &Client, args: RequestInputArgs) -> anyhow::Result<ExitCode> {
    let full = client.request_input(RequestId(args.request)).await?;
    print_json(&full.input)?;
    Ok(ExitCode::SUCCESS)
}

/// `navak answer <request> --allow|--allow-session|--deny|--cancel`.
pub(crate) async fn answer(client: &Client, args: AnswerArgs) -> anyhow::Result<ExitCode> {
    let answer = answer_from(&args)?;
    let id = RequestId(args.request.clone());
    match args.remember {
        None => client.answer_request(id, answer).await?,
        Some(place) => {
            let scope = match place {
                crate::args::RememberWhere::Session => navak_ipc::RememberScope::Session,
                crate::args::RememberWhere::Project => navak_ipc::RememberScope::Project,
            };
            client.answer_request_remembering(id, answer, scope).await?;
        }
    }
    println!("{}: answered", args.request);
    Ok(ExitCode::SUCCESS)
}

fn answer_from(args: &AnswerArgs) -> anyhow::Result<RequestAnswer> {
    let decision = if args.allow {
        RequestDecision::AllowOnce
    } else if args.allow_session {
        RequestDecision::AllowSession
    } else if args.deny {
        RequestDecision::Deny
    } else {
        RequestDecision::Cancel
    };
    let mut answer = RequestAnswer::new(decision);
    answer.message.clone_from(&args.message);
    answer.suggestion = args.suggestion;
    if let Some(input) = &args.input {
        answer.updated_input =
            Some(serde_json::from_str(input).context("--input must be a JSON object")?);
    }
    if let Some(json) = &args.answers_json {
        if !args.answers.is_empty() {
            anyhow::bail!("give the answers either with --answer or with --answers-json");
        }
        let answers: BTreeMap<String, QuestionAnswer> = serde_json::from_str(json)
            .context("--answers-json must map each question to a label or a list of labels")?;
        answer.answers = Some(answers);
    }
    if !args.answers.is_empty() {
        let mut answers: BTreeMap<String, QuestionAnswer> = BTreeMap::new();
        for pair in &args.answers {
            // The first `=` ends the question: a free-text answer may hold
            // more of them. A question holding one needs --answers-json.
            let (question, label) = pair
                .split_once('=')
                .with_context(|| format!("--answer {pair:?} is not QUESTION=LABEL"))?;
            let label = label.to_owned();
            let merged = match answers.remove(question) {
                None => QuestionAnswer::One(label),
                Some(QuestionAnswer::One(first)) => QuestionAnswer::Many(vec![first, label]),
                Some(QuestionAnswer::Many(mut all)) => {
                    all.push(label);
                    QuestionAnswer::Many(all)
                }
            };
            answers.insert(question.to_owned(), merged);
        }
        answer.answers = Some(answers);
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::*;
    use crate::args::{Cli, Command};

    fn parsed(line: &[&str]) -> AnswerArgs {
        match Cli::try_parse_from(line).map(|cli| cli.command) {
            Ok(Command::Answer(args)) => args,
            _ => panic!("not an answer: {line:?}"),
        }
    }

    #[test]
    fn answers_to_a_question_should_gather_labels_by_question() {
        let args = parsed(&[
            "navak",
            "answer",
            "r1",
            "--allow",
            "--answer",
            "Fruits?=Apple",
            "--answer",
            "Fruits?=Pear",
            "--answer",
            "Colour?=Зелёный",
        ]);

        let answer = answer_from(&args).unwrap();

        assert_eq!(answer.decision, RequestDecision::AllowOnce);
        assert_eq!(
            answer.answers.unwrap(),
            BTreeMap::from([
                (
                    "Colour?".to_owned(),
                    QuestionAnswer::One("Зелёный".to_owned())
                ),
                (
                    "Fruits?".to_owned(),
                    QuestionAnswer::Many(vec!["Apple".to_owned(), "Pear".to_owned()])
                ),
            ])
        );
    }

    #[test]
    fn a_free_text_answer_holding_an_equals_sign_should_keep_its_question() {
        let args = parsed(&[
            "navak",
            "answer",
            "r1",
            "--allow",
            "--answer",
            "Configuration?=MODE=dev",
        ]);

        let answer = answer_from(&args).unwrap();

        assert_eq!(
            answer.answers.unwrap(),
            BTreeMap::from([(
                "Configuration?".to_owned(),
                QuestionAnswer::One("MODE=dev".to_owned())
            )]),
            "the question and its answer were cut in the wrong place"
        );
    }

    #[test]
    fn answers_given_as_json_should_keep_any_question_and_label_whole() {
        let args = parsed(&[
            "navak",
            "answer",
            "r1",
            "--allow",
            "--answers-json",
            r#"{"Is a=b?": "MODE=dev", "Fruits?": ["Apple", "Pear"]}"#,
        ]);
        let both = parsed(&[
            "navak",
            "answer",
            "r1",
            "--allow",
            "--answer",
            "Q?=A",
            "--answers-json",
            r#"{"Q?": "A"}"#,
        ]);

        let answer = answer_from(&args).unwrap();

        assert_eq!(
            answer.answers.unwrap(),
            BTreeMap::from([
                (
                    "Fruits?".to_owned(),
                    QuestionAnswer::Many(vec!["Apple".to_owned(), "Pear".to_owned()])
                ),
                (
                    "Is a=b?".to_owned(),
                    QuestionAnswer::One("MODE=dev".to_owned())
                ),
            ])
        );
        assert!(answer_from(&both).is_err());
    }

    #[test]
    fn an_answer_should_need_exactly_one_decision() {
        let none = Cli::try_parse_from(["navak", "answer", "r1"]);
        let two = Cli::try_parse_from(["navak", "answer", "r1", "--allow", "--deny"]);
        let deny = parsed(&["navak", "answer", "r1", "--deny", "--message", "not here"]);

        assert!(none.is_err() && two.is_err());
        let answer = answer_from(&deny).unwrap();
        assert_eq!(answer.decision, RequestDecision::Deny);
        assert_eq!(answer.message.as_deref(), Some("not here"));
    }
}
