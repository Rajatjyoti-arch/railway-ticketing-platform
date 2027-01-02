use super::{Body, Error, Fixture, Request, StatusCode, Uuid, http, to_bytes};
use railway_api::{accounts, mail::Mailer, passengers::Traveller, reservation::Reservations};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tower::ServiceExt;

/// The smallest mail server that keeps what it receives.
#[derive(Clone, Default)]
struct Inbox(Arc<Mutex<Vec<String>>>);

impl Inbox {
    async fn open(&self) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("smtp://{}", listener.local_addr().unwrap());
        let inbox = self.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let inbox = inbox.clone();
                tokio::spawn(async move { inbox.serve(socket).await });
            }
        });
        url
    }

    async fn serve(&self, socket: tokio::net::TcpStream) -> std::io::Result<()> {
        let (read, mut write) = socket.into_split();
        let mut lines = BufReader::new(read).lines();
        write.write_all(b"220 test\r\n").await?;
        while let Some(line) = lines.next_line().await? {
            let answer = match line.get(..4).unwrap_or_default() {
                "EHLO" => "250 test\r\n",
                "DATA" => {
                    write.write_all(b"354 go\r\n").await?;
                    let mut message = String::new();
                    while let Some(line) = lines.next_line().await? {
                        if line == "." {
                            break;
                        }
                        message += &line;
                        message.push('\n');
                    }
                    self.0.lock().unwrap().push(message);
                    "250 kept\r\n"
                }
                "QUIT" => return write.write_all(b"221 bye\r\n").await,
                _ => "250 ok\r\n",
            };
            write.write_all(answer.as_bytes()).await?;
        }
        Ok(())
    }

    /// Subjects and decoded text of everything received so far.
    fn take(&self) -> Vec<String> {
        let messages = std::mem::take(&mut *self.0.lock().unwrap());
        messages.iter().map(|raw| decode(raw)).collect()
    }
}

/// Undo quoted-printable, which wraps long lines and escapes other alphabets.
fn decode(raw: &str) -> String {
    let joined = raw.replace("=\n", "");
    let (mut bytes, mut rest) = (Vec::new(), joined.as_bytes());
    while let [first, tail @ ..] = rest {
        let hex = tail.get(..2).and_then(|h| std::str::from_utf8(h).ok());
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(value) if *first == b'=' => {
                bytes.push(value);
                rest = &tail[2..];
            }
            _ => {
                bytes.push(*first);
                rest = tail;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn token(message: &str, page: &str) -> String {
    let start = message.find(&format!("/{page}#")).unwrap() + page.len() + 2;
    message[start..start + 64].to_owned()
}

struct Post {
    inbox: Inbox,
    mailer: Mailer,
    service: Reservations,
}

impl Post {
    async fn new(f: &Fixture) -> Self {
        let inbox = Inbox::default();
        let url = inbox.open().await;
        let from = "Railpass <tickets@example.com>";
        Self {
            mailer: Mailer::new(
                f.service.pool().clone(),
                &url,
                from,
                "http://127.0.0.1:8080",
            )
            .unwrap(),
            service: f.service.clone().require_confirmed_email(true),
            inbox,
        }
    }

    async fn deliver(&self) -> Vec<String> {
        while self.mailer.send_due().await.unwrap() > 0 {}
        self.inbox.take()
    }

    async fn call(&self, path: &str, body: Value) -> (StatusCode, Value) {
        let pool = self.service.pool().clone();
        let app = http::router(self.service.clone(), None, Default::default(), pool, None);
        let request = Request::post(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let answer = app.oneshot(request).await.unwrap();
        let status = answer.status();
        let bytes = to_bytes(answer.into_body(), 4096).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn booking_needs_a_confirmed_address_and_the_ticket_arrives_by_email() {
    let f = Fixture::new(4, 120).await;
    let post = Post::new(&f).await;
    let pool = f.service.pool();
    let (owner, _) = accounts::register(pool, "Asha Rao", "asha@example.com", "long enough 1")
        .await
        .unwrap();
    let hold = |key: &'static str| post.service.hold(owner, key, f.request(0, 3, 1));
    assert!(matches!(hold("a").await, Err(Error::EmailUnconfirmed)));
    let wait = post
        .service
        .join_waitlist(owner, "w", f.request(0, 3, 1), None, false)
        .await;
    assert!(matches!(wait, Err(Error::EmailUnconfirmed)));
    assert_eq!(f.count("bookings").await, 0);

    let [message] = &post.deliver().await[..] else {
        panic!("one message")
    };
    assert!(message.contains("Subject: Confirm your email address"));
    let link = token(message, "confirm-email");
    // The database keeps only a digest, so reading it gives no usable link.
    let stored: String = sqlx::query_scalar("SELECT string_agg(l::text,'') FROM email_links l")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(!stored.contains(&link));
    let body = json!({"token":link});
    let (status, _) = post.call("/v1/auth/confirm-email", body.clone()).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, answer) = post.call("/v1/auth/confirm-email", body).await;
    assert_eq!(
        (status, &answer["code"]),
        (StatusCode::GONE, &json!("link_expired"))
    );

    let booking = hold("a").await.unwrap();
    let people = vec![Traveller {
        name: "<b>Dev</b> Rao".into(),
        age: 30,
    }];
    post.service
        .set_travellers(owner, booking.id, &people)
        .await
        .unwrap();
    assert!(
        post.deliver().await.is_empty(),
        "nothing is said about an unpaid hold"
    );
    post.service.confirm(owner, booking.id).await.unwrap();
    let [ticket] = &post.deliver().await[..] else {
        panic!("one ticket")
    };
    let paid = post.service.get(owner, booking.id).await.unwrap();
    assert!(ticket.contains(&paid.pnr.unwrap()));
    assert!(ticket.contains("Not valid for travel"));
    assert!(ticket.contains("&lt;b&gt;Dev&lt;/b&gt; Rao: seat 1"));
    post.service.cancel(owner, booking.id).await.unwrap();
    let [cancelled] = &post.deliver().await[..] else {
        panic!("one message")
    };
    assert!(cancelled.contains("Trip cancelled"));
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn sign_up_reveals_nothing_about_existing_addresses() {
    let f = Fixture::new(1, 120).await;
    let post = Post::new(&f).await;
    let pool = f.service.pool();
    // An address already in use, whose first email we clear out of the way.
    accounts::register(pool, "Asha Rao", "asha@example.com", "long enough 1")
        .await
        .unwrap();
    post.deliver().await;
    let join = |name: &'static str, email: &'static str| {
        post.call(
            "/v1/auth/register",
            json!({"name": name, "email": email, "password": "long enough 9"}),
        )
    };
    let taken = join("Some One", "Asha@Example.com").await;
    let fresh = join("New Person", "new@example.com").await;
    assert_eq!(taken, fresh, "the answer must not reveal accounts");
    assert_eq!(taken.0, StatusCode::ACCEPTED);
    assert!(taken.1.is_null(), "sign-up does not return a session here");
    // The taken address still has exactly one account; the new one was created.
    let count = |email: &'static str| {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM accounts WHERE email=$1").bind(email)
    };
    assert_eq!(count("asha@example.com").fetch_one(pool).await.unwrap(), 1);
    assert_eq!(count("new@example.com").fetch_one(pool).await.unwrap(), 1);
    // A new address gets a link to confirm it; a taken one gets a link to sign in.
    // Each link must reach the right address, not merely appear somewhere.
    let messages = post.deliver().await;
    assert_eq!(messages.len(), 2, "each sign-up sends one email");
    let to = |addr: &str| {
        messages
            .iter()
            .find(|m| m.contains(addr))
            .unwrap_or_else(|| panic!("no message addressed to {addr}"))
    };
    assert!(
        to("new@example.com").contains("/confirm-email#"),
        "the new address receives a confirmation link"
    );
    assert!(
        to("asha@example.com").contains("/new-password#"),
        "the taken address receives a sign-in link, not an error"
    );
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_reset_link_works_once_and_takes_a_falsely_registered_account_back() {
    let f = Fixture::new(1, 120).await;
    let post = Post::new(&f).await;
    let pool = f.service.pool();
    // Someone else registered this address and is signed in.
    let (owner, intruder) =
        accounts::register(pool, "Not Asha", "asha@example.com", "long enough 1")
            .await
            .unwrap();
    post.deliver().await;
    let forgot =
        |email: &'static str| post.call("/v1/auth/forgot-password", json!({"email":email}));
    let known = forgot("Asha@Example.com").await;
    let unknown = forgot("nobody@example.com").await;
    assert_eq!(known, unknown, "the answer must not reveal accounts");
    assert_eq!(known.0, StatusCode::ACCEPTED);
    forgot("asha@example.com").await;
    let messages = post.deliver().await;
    assert_eq!(messages.len(), 1, "repeated requests send one message");
    let link = token(&messages[0], "new-password");
    let choose = |token: String, new: &'static str| {
        post.call("/v1/auth/new-password", json!({"token":token,"new":new}))
    };
    // A confirmation link must not change a password, and a weak one is refused.
    assert_eq!(
        choose("0".repeat(64), "long enough 2").await.0,
        StatusCode::GONE
    );
    assert_eq!(
        choose(link.clone(), "short").await.0,
        StatusCode::BAD_REQUEST
    );
    let (a, b) = tokio::join!(
        choose(link.clone(), "long enough 2"),
        choose(link.clone(), "long enough 3")
    );
    let mut answers = [a.0, b.0];
    answers.sort();
    assert_eq!(answers, [StatusCode::OK, StatusCode::GONE], "one use only");
    let session = railway_api::sessions::authenticate(pool, &intruder).await;
    assert!(session.unwrap().is_none());
    let confirmed: bool =
        sqlx::query_scalar("SELECT email_verified_at IS NOT NULL FROM accounts WHERE owner_id=$1")
            .bind(owner)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(confirmed);

    sqlx::query("UPDATE emails SET created_at=created_at-interval '3 minutes'")
        .execute(pool)
        .await
        .unwrap();
    forgot("asha@example.com").await;
    let late = token(&post.deliver().await[0], "new-password");
    sqlx::query("UPDATE email_links SET expires_at=now()-interval '1 second'")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(choose(late, "long enough 4").await.0, StatusCode::GONE);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_mail_outage_delays_messages_and_waitlist_offers_are_announced() {
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    let (owner, _) = accounts::register(pool, "Asha Rao", "asha@example.com", "long enough 1")
        .await
        .unwrap();
    let from = "tickets@example.com";
    // Nothing listens on this port.
    let down = Mailer::new(pool.clone(), "smtp://127.0.0.1:9", from, "http://localhost").unwrap();
    assert_eq!(down.send_due().await.unwrap(), 1);
    assert_eq!(
        down.send_due().await.unwrap(),
        0,
        "it pauses before trying again"
    );
    let post = Post::new(&f).await;
    let ready = "UPDATE emails SET retry_after=now()";
    sqlx::query(ready).execute(pool).await.unwrap();
    let link = token(&post.deliver().await[0], "confirm-email");
    accounts::confirm_email(pool, &link).await.unwrap();

    let blocker = f
        .service
        .hold(Uuid::new_v4(), "first", f.request(0, 3, 1))
        .await;
    post.service
        .join_waitlist(owner, "wait", f.request(0, 3, 1), None, false)
        .await
        .unwrap();
    f.force_due(blocker.unwrap().id).await;
    post.service.expire_due().await.unwrap();
    post.service.promote_waiters().await.unwrap();
    // Two servers sending at once must not repeat a message.
    let (a, b) = tokio::join!(post.mailer.send_due(), post.mailer.send_due());
    assert_eq!(a.unwrap() + b.unwrap(), 1);
    let [offer] = &post.inbox.take()[..] else {
        panic!("one offer")
    };
    assert!(offer.contains("Seats are waiting for you"));
    assert!(offer.contains("/trip/"));
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn parallel_requests_send_one_link_and_a_stranger_cannot_use_them_all_up() {
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    accounts::register(pool, "Asha Rao", "asha@example.com", "long enough 1")
        .await
        .unwrap();
    let ask = || railway_api::mail::request_link(pool, "asha@example.com", "reset");
    let resets = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM emails WHERE kind='reset'")
            .fetch_one(pool)
            .await
            .unwrap()
    };
    let (a, b, c, d) = tokio::join!(ask(), ask(), ask(), ask());
    for answer in [a, b, c, d] {
        answer.unwrap();
    }
    assert_eq!(resets().await, 1);
    let later = "UPDATE emails SET created_at=created_at-interval '3 minutes'";
    for _ in 0..5 {
        sqlx::query(later).execute(pool).await.unwrap();
        ask().await.unwrap();
    }
    assert_eq!(resets().await, 3);
    // By the time the first link expires, its owner can ask again.
    let old = "UPDATE emails SET created_at=created_at-interval '20 minutes'";
    sqlx::query(old).execute(pool).await.unwrap();
    ask().await.unwrap();
    assert_eq!(resets().await, 4);
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_reset_wins_over_sign_ins_and_password_changes_already_under_way() {
    let f = Fixture::new(1, 120).await;
    let pool = f.service.pool();
    let (owner, _) = accounts::register(pool, "Asha Rao", "asha@example.com", "long enough 1")
        .await
        .unwrap();
    let network = std::net::Ipv4Addr::LOCALHOST.into();
    let mut reset = pool.begin().await.unwrap();
    // The reset holds the account while both requests check the old password.
    sqlx::query("UPDATE accounts SET password_hash=password_hash||'new' WHERE owner_id=$1")
        .bind(owner)
        .execute(&mut *reset)
        .await
        .unwrap();
    let (one, two) = (pool.clone(), pool.clone());
    let change = tokio::spawn(async move {
        accounts::change_password(&one, owner, "long enough 1", "long enough 2", network).await
    });
    let login = tokio::spawn(async move {
        accounts::login(&two, "asha@example.com", "long enough 1", network).await
    });
    let blocked = "SELECT count(*) FROM pg_stat_activity
                   WHERE datname=current_database() AND wait_event_type='Lock'";
    for i in 0.. {
        let waiting: i64 = sqlx::query_scalar(blocked).fetch_one(pool).await.unwrap();
        if waiting >= 2 {
            break;
        }
        assert!(i < 200, "both requests must wait for the reset");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    sqlx::query("DELETE FROM api_sessions")
        .execute(&mut *reset)
        .await
        .unwrap();
    reset.commit().await.unwrap();
    assert!(matches!(change.await.unwrap(), Err(Error::LoginFailed)));
    assert!(matches!(login.await.unwrap(), Err(Error::LoginFailed)));
    assert_eq!(f.count("api_sessions").await, 0);
    let kept: bool =
        sqlx::query_scalar("SELECT password_hash LIKE '%new' FROM accounts WHERE owner_id=$1")
            .bind(owner)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(kept, "the reset password stays");
    f.clean().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_failed_sign_up_leaves_the_address_free_and_stale_news_is_not_sent() {
    let f = Fixture::new(1, 120).await;
    let post = Post::new(&f).await;
    let pool = f.service.pool();
    let join = || accounts::register(pool, "Asha Rao", "asha@example.com", "long enough 1");
    let rename = |sql: &'static str| sqlx::raw_sql(sql).execute(pool);
    rename("ALTER TABLE emails RENAME TO broken").await.unwrap();
    assert!(join().await.is_err());
    rename("ALTER TABLE broken RENAME TO emails").await.unwrap();
    let (owner, _) = join().await.unwrap();
    let link = token(&post.deliver().await[0], "confirm-email");
    accounts::confirm_email(pool, &link).await.unwrap();

    // Booked and cancelled before the mail worker got to it.
    let booking = post
        .service
        .hold(owner, "a", f.request(0, 3, 1))
        .await
        .unwrap();
    post.service.confirm(owner, booking.id).await.unwrap();
    post.service.cancel(owner, booking.id).await.unwrap();
    let [only] = &post.deliver().await[..] else {
        panic!("one message")
    };
    assert!(only.contains("Trip cancelled"));

    // Offered and already paid.
    let blocker = f
        .service
        .hold(Uuid::new_v4(), "b", f.request(0, 3, 1))
        .await;
    let entry = post
        .service
        .join_waitlist(owner, "w", f.request(0, 3, 1), None, false)
        .await
        .unwrap();
    f.force_due(blocker.unwrap().id).await;
    post.service.expire_due().await.unwrap();
    post.service.promote_waiters().await.unwrap();
    let entry = post.service.waitlist_status(owner, entry.id).await.unwrap();
    post.service
        .confirm(owner, entry.booking_id.unwrap())
        .await
        .unwrap();
    let [only] = &post.deliver().await[..] else {
        panic!("one message")
    };
    assert!(only.contains("Your ticket"));
    f.clean().await;
}
