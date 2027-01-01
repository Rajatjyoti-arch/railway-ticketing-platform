//! Turns "Delhi to Kolkata tomorrow, 2 people in 3AC" into the fields of the search form.
//!
//! A language model only reports what the sentence says. Dates are worked out here, the site
//! matches the places to real stations, and the ordinary search finds the trains. So the model
//! can misread a sentence, but it cannot invent a train, a price or a seat.
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use chrono::{Datelike, Days, NaiveDate, Weekday};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;

const LONGEST_QUESTION: usize = 300;
/// The website gives up five seconds later, so it always receives this answer.
const PATIENCE: Duration = Duration::from_secs(40);

const INSTRUCTIONS: &str = r#"You fill in a train search form for India. The passenger writes in English, Hindi or Hinglish. Copy only what they say. What they do not say is null. Answer with JSON only.

from: the city or station they leave, in English letters. In Hindi it comes before "se".
to: the city or station they travel to, in English letters.
day: the day they name, one of today (aaj), tomorrow (kal), overmorrow (parso, day after tomorrow), or a weekday. Write a calendar date as day/month, so 14 March is 14/3. Passengers also write the day first.
class: SL sleeper. 3A third AC or AC 3 tier. 2A second AC. 1A first AC. 3E AC 3 economy. CC chair car. EC only if they say executive. FC first class without AC. 2S second sitting. A train's name is not a class.
passengers: everyone who travels, including the speaker.

Questions about trains, prices or times between two places are trips too. If the sentence is not about a trip, everything is null."#;

/// Worked examples teach a small model more than longer instructions do.
const EXAMPLES: [(&str, &str); 5] = [
    (
        "surat se indore parso, teen log",
        r#"{"from":"Surat","to":"Indore","day":"overmorrow","class":null,"passengers":3}"#,
    ),
    (
        "Me and my two brothers want AC 2 tier from Nagpur to Bhopal on 14 March",
        r#"{"from":"Nagpur","to":"Bhopal","day":"14/3","class":"2A","passengers":3}"#,
    ),
    (
        "tatkal to Guwahati from Gaya on wednesday in chair car",
        r#"{"from":"Gaya","to":"Guwahati","day":"wednesday","class":"CC","passengers":null}"#,
    ),
    (
        "how much is a train from Raipur to Ranchi",
        r#"{"from":"Raipur","to":"Ranchi","day":null,"class":null,"passengers":null}"#,
    ),
    (
        "What should I cook tonight?",
        r#"{"from":null,"to":null,"day":null,"class":null,"passengers":null}"#,
    ),
];

#[derive(Clone)]
struct Assistant {
    client: Client,
    endpoint: String,
    /// A model on an ordinary computer answers one question at a time.
    turn: Arc<Semaphore>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Question {
    text: String,
}

/// What the model may answer. Anything else is refused.
#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Heard {
    from: Option<String>,
    to: Option<String>,
    day: Option<String>,
    class: Option<String>,
    passengers: Option<u32>,
}

/// The fields that were understood. The website matches the places to stations.
#[derive(Debug, PartialEq, Serialize)]
struct Trip {
    from: Option<String>,
    to: Option<String>,
    date: Option<NaiveDate>,
    class: Option<String>,
    passengers: Option<u32>,
    quota: Option<&'static str>,
}

/// `address` is an OpenAI-compatible server, such as `http://127.0.0.1:8081/v1`.
pub fn router(address: &str) -> Result<Router, &'static str> {
    let url = reqwest::Url::parse(address).map_err(|_| "AI_URL is not an address")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("AI_URL must use http or https");
    }
    let client = Client::builder()
        .timeout(PATIENCE)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "AI client could not start")?;
    Ok(Router::new()
        .route("/v1/ask", post(ask))
        .layer(DefaultBodyLimit::max(4096))
        .with_state(Assistant {
            client,
            endpoint: format!("{}/chat/completions", address.trim_end_matches('/')),
            turn: Arc::new(Semaphore::new(1)),
        }))
}

async fn ask(State(assistant): State<Assistant>, Json(question): Json<Question>) -> Response {
    let text = question.text.trim();
    if text.is_empty() || text.chars().count() > LONGEST_QUESTION {
        return refuse(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "Describe the trip in one or two sentences",
        );
    }
    // The wait for a turn counts towards the same limit as the answer.
    let heard = tokio::time::timeout(PATIENCE, async {
        let _turn = assistant.turn.acquire().await.ok()?;
        assistant.listen(text).await
    });
    match heard.await {
        Ok(Some(heard)) => Json(trip(heard, text, today())).into_response(),
        _ => refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "assistant_unavailable",
            "The AI is starting or busy. Try again in a minute, or fill in the form yourself",
        ),
    }
}

fn refuse(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({"code": code, "message": message}))).into_response()
}

impl Assistant {
    async fn listen(&self, text: &str) -> Option<Heard> {
        let result = async {
            self.client
                .post(&self.endpoint)
                .json(&prompt(text))
                .send()
                .await?
                .error_for_status()?
                .json::<Value>()
                .await
        };
        // Questions can hold personal plans, so neither they nor the answers are logged.
        let answer = result
            .await
            .inspect_err(|error| tracing::warn!(%error, "assistant did not answer"))
            .ok()?;
        let content = answer["choices"][0]["message"]["content"].as_str();
        let heard = content.and_then(|content| serde_json::from_str(content).ok());
        if heard.is_none() {
            tracing::warn!("assistant answer was not the agreed JSON");
        }
        heard
    }
}

fn prompt(text: &str) -> Value {
    let mut messages = vec![json!({"role": "system", "content": INSTRUCTIONS})];
    for (question, answer) in EXAMPLES {
        messages.push(json!({"role": "user", "content": question}));
        messages.push(json!({"role": "assistant", "content": answer}));
    }
    messages.push(json!({"role": "user", "content": text}));
    json!({
        "model": "default", "messages": messages, "temperature": 0, "max_tokens": 150,
        // Thinking aloud first would take a minute on an ordinary computer.
        "chat_template_kwargs": {"enable_thinking": false},
        "response_format": {"type": "json_schema", "json_schema": {"name": "trip", "schema": {
            "type": "object", "additionalProperties": false,
            "required": ["from", "to", "day", "class", "passengers"], "properties": {
                "from": {"type": ["string", "null"], "maxLength": 60},
                "to": {"type": ["string", "null"], "maxLength": 60},
                "day": {"anyOf": [{"type": "string", "pattern": "^[0-9]{1,2}/[0-9]{1,2}$"}, {"enum": ["today", "tomorrow", "overmorrow", "monday", "tuesday",
                    "wednesday", "thursday", "friday", "saturday", "sunday", null]}]},
                "class": {"enum": ["SL", "3A", "2A", "1A", "3E", "CC", "EC", "FC", "2S", null]},
                "passengers": {"type": ["integer", "null"]}
            }
        }}}
    })
}

fn today() -> NaiveDate {
    let india = chrono::FixedOffset::east_opt(19_800).expect("India is 5:30 ahead");
    chrono::Utc::now().with_timezone(&india).date_naive()
}

fn trip(heard: Heard, text: &str, today: NaiveDate) -> Trip {
    let place = |name: Option<String>| {
        name.map(|name| name.trim().to_owned())
            .filter(|name| (1..=60).contains(&name.chars().count()))
    };
    let classes = ["SL", "3A", "2A", "1A", "3E", "CC", "EC", "FC", "2S"];
    Trip {
        // A weekday in the sentence is certain, and the model's reading of it is not. Only a
        // calendar date says more, as in "Friday 15 January".
        date: heard
            .day
            .as_deref()
            .filter(|day| day.contains('/'))
            .or_else(|| weekday(text))
            .or(heard.day.as_deref())
            .and_then(|day| travel_date(day, today)),
        from: place(heard.from),
        to: place(heard.to),
        class: heard.class.filter(|class| classes.contains(&&**class)),
        passengers: heard.passengers.filter(|count| (1..=99).contains(count)),
        quota: wants_tatkal(text).then_some("TATKAL"),
    }
}

fn wants_tatkal(text: &str) -> bool {
    let text = text.to_lowercase();
    let words: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let refuses = |word: Option<&&str>, no: &[&str]| word.is_some_and(|word| no.contains(word));
    words.iter().enumerate().any(|(at, word)| {
        *word == "tatkal"
            && !refuses(words[..at].last(), &["no", "not", "non", "without"])
            && !refuses(words.get(at + 1), &["nahi", "nahin", "mat"])
    })
}

fn weekday(text: &str) -> Option<&'static str> {
    let text = text.to_lowercase();
    let names = [
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
    ];
    let mut named = names.into_iter().filter(|name| text.contains(name));
    named.next().filter(|_| named.next().is_none())
}

/// Small models are poor at calendars, so they only repeat the words and this does the sums.
fn travel_date(day: &str, today: NaiveDate) -> Option<NaiveDate> {
    if let Some((date, month)) = day.split_once('/') {
        let (date, month) = (date.parse().ok()?, month.parse().ok()?);
        let this_year = NaiveDate::from_ymd_opt(today.year(), month, date);
        return match this_year {
            Some(day) if day >= today => Some(day),
            // In December, 5 January is next month. 29 February may not exist in either year.
            _ => NaiveDate::from_ymd_opt(today.year() + 1, month, date),
        };
    }
    let ahead = match day {
        "today" => 0,
        "tomorrow" => 1,
        "overmorrow" => 2,
        // On a Friday, "Friday" means the next one. Today has its own word.
        name => {
            let wanted: Weekday = name.parse().ok()?;
            (wanted.num_days_from_monday() + 6 - today.weekday().num_days_from_monday()) % 7 + 1
        }
    };
    today.checked_add_days(Days::new(ahead.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> NaiveDate {
        text.parse().unwrap()
    }

    #[test]
    fn dates_come_from_the_calendar() {
        // 1 January 2027 is a Friday.
        for (said, today, expected) in [
            ("today", "2027-01-01", "2027-01-01"),
            ("tomorrow", "2027-01-01", "2027-01-02"),
            ("overmorrow", "2027-01-01", "2027-01-03"),
            ("saturday", "2027-01-01", "2027-01-02"),
            ("thursday", "2027-01-01", "2027-01-07"),
            ("friday", "2027-01-01", "2027-01-08"),
            ("25/01", "2027-01-01", "2027-01-25"),
            ("1/1", "2027-01-01", "2027-01-01"),
            ("5/1", "2026-12-30", "2027-01-05"),
            ("29/2", "2027-03-01", "2028-02-29"),
        ] {
            assert_eq!(travel_date(said, day(today)), Some(day(expected)), "{said}");
        }
        for nonsense in ["", "someday", "31/2", "1/13", "/", "-1/2"] {
            assert_eq!(travel_date(nonsense, day("2027-01-01")), None, "{nonsense}");
        }
    }

    #[test]
    fn only_sensible_answers_pass() {
        let heard = Heard {
            from: Some(" Delhi ".into()),
            to: Some("x".repeat(61)),
            class: Some("VIP".into()),
            passengers: Some(0),
            ..Heard::default()
        };
        let expected = Trip {
            from: Some("Delhi".into()),
            to: None,
            date: None,
            class: None,
            passengers: None,
            quota: Some("TATKAL"),
        };
        assert_eq!(trip(heard, "VIP Tatkal", day("2027-01-01")), expected);
    }

    #[test]
    fn a_weekday_in_the_sentence_wins() {
        let date = |text: &str| {
            let day_heard = Heard {
                day: Some("today".into()),
                ..Heard::default()
            };
            trip(day_heard, text, day("2027-01-01")).date
        };
        assert_eq!(date("Pune by Monday"), Some(day("2027-01-04")));
        assert_eq!(date("Monday or Tuesday"), Some(day("2027-01-01")));
        assert_eq!(date("aaj"), Some(day("2027-01-01")));
        let dated = Heard {
            day: Some("15/1".into()),
            ..Heard::default()
        };
        let trip = trip(dated, "Friday 15 January", day("2027-01-01"));
        assert_eq!(trip.date, Some(day("2027-01-15")));
    }

    #[test]
    fn tatkal_can_be_refused() {
        for yes in ["Tatkal to Pune", "pune, tatkal!", "no AC, tatkal please"] {
            assert!(wants_tatkal(yes), "{yes}");
        }
        for no in [
            "Pune",
            "not tatkal",
            "without Tatkal",
            "tatkal nahi chahiye",
        ] {
            assert!(!wants_tatkal(no), "{no}");
        }
    }

    #[test]
    fn the_examples_follow_the_rules() {
        for (_, answer) in EXAMPLES {
            serde_json::from_str::<Heard>(answer).unwrap();
        }
    }

    #[test]
    fn the_address_is_checked() {
        assert!(router("http://127.0.0.1:8081/v1").is_ok());
        assert!(router("file:///etc/passwd").is_err());
        assert!(router("model").is_err());
    }
}
