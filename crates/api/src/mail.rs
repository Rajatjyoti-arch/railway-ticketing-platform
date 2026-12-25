//! Email through any SMTP server. Messages are stored with the change they report and
//! sent afterwards, so a mail outage never blocks a booking and no message is lost.
use crate::reservation::Error;
use chrono::{DateTime, FixedOffset, Utc};
use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    message::{Mailbox, MultiPart},
};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

const BATCH: i64 = 10;
const NOT_A_TICKET: &str = "Test ticket. Not valid for travel, and not issued by Indian Railways.";

pub struct Mailer {
    pool: PgPool,
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
    site: String,
}

/// Queue one message about a booking, inside the transaction that changed it. Only
/// confirmed addresses receive them, and each message is queued once.
pub(crate) async fn about_booking(
    tx: &mut Transaction<'_, Postgres>,
    booking: Uuid,
    kind: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO emails(owner_id,kind,booking_id)
         SELECT b.owner_id,$2,b.id FROM bookings b JOIN accounts a USING (owner_id)
         WHERE b.id=$1 AND a.email_verified_at IS NOT NULL ON CONFLICT DO NOTHING",
    )
    .bind(booking)
    .bind(kind)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Queue a link to confirm an address or choose a new password. The answer is the
/// same whether or not the account exists. An account gets one message of each kind
/// every two minutes, and three in half an hour. Reset links last that long, so a
/// stranger who uses up the limit leaves the owner with a link that still works.
pub async fn request_link(pool: &PgPool, email: &str, purpose: &str) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    queue_link(&mut tx, email, purpose).await?;
    tx.commit().await
}

/// The same, as part of a transaction that is already open.
pub(crate) async fn queue_link(
    tx: &mut Transaction<'_, Postgres>,
    email: &str,
    purpose: &str,
) -> Result<(), sqlx::Error> {
    // Lock first and count in the next statement, so parallel requests see each other.
    let owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT owner_id FROM accounts WHERE email=$1
           AND ($2='reset' OR email_verified_at IS NULL) FOR NO KEY UPDATE",
    )
    .bind(email)
    .bind(purpose)
    .fetch_optional(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO emails(owner_id,kind)
         SELECT $1,$2 FROM (SELECT count(*) AS sent,max(created_at) AS latest FROM emails
             WHERE owner_id=$1 AND kind=$2 AND created_at>clock_timestamp()-interval '30 minutes') recent
         WHERE $1 IS NOT NULL AND sent<3
           AND (latest IS NULL OR latest<=clock_timestamp()-interval '2 minutes')",
    )
    .bind(owner)
    .bind(purpose)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Use up a link. Returns its account when the link is genuine, current and unused.
pub(crate) async fn redeem(
    tx: &mut Transaction<'_, Postgres>,
    token: &str,
    purpose: &str,
) -> Result<Uuid, Error> {
    sqlx::query_scalar(
        "DELETE FROM email_links l USING accounts a
         WHERE l.token_digest=$1 AND l.purpose=$2 AND l.expires_at>clock_timestamp()
           AND a.owner_id=l.owner_id AND a.email=l.email RETURNING l.owner_id",
    )
    .bind(Sha256::digest(token.as_bytes()).to_vec())
    .bind(purpose)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::LinkExpired)
}

#[derive(FromRow)]
struct Due {
    id: Uuid,
    owner_id: Uuid,
    kind: String,
    booking_id: Option<Uuid>,
    waitlist_id: Option<Uuid>,
    email: String,
    display_name: String,
}

#[derive(FromRow)]
struct Trip {
    state: Option<String>,
    service_code: String,
    service_name: Option<String>,
    origin: String,
    destination: String,
    departs: Option<DateTime<Utc>>,
    arrives: Option<DateTime<Utc>>,
    travel_class: String,
    pnr: Option<String>,
    fare_minor: Option<i64>,
    refund_minor: Option<i64>,
    expires_at: Option<DateTime<Utc>>,
    people: Vec<String>,
    seats: Vec<i32>,
}

/// One message as paragraphs, shared by its plain text and HTML forms.
struct Letter {
    subject: String,
    lines: Vec<String>,
    button: (&'static str, String),
    after: Vec<String>,
}

impl Mailer {
    /// `smtp_url` is `smtps://user:password@host` for a real provider. Plain `smtp://`
    /// is accepted only on this machine, because it would expose the password.
    pub fn new(pool: PgPool, smtp_url: &str, from: &str, site: &str) -> Result<Self, String> {
        let url = reqwest::Url::parse(smtp_url).map_err(|_| "SMTP_URL is not an address")?;
        let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        let private = url.scheme() == "smtps"
            || url
                .query_pairs()
                .any(|(k, v)| k == "tls" && v == "required");
        if !private && !local {
            return Err("SMTP_URL needs smtps:// or ?tls=required".into());
        }
        let web = reqwest::Url::parse(site).map_err(|_| "PUBLIC_URL is not an address")?;
        let loopback = matches!(web.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        if web.scheme() != "https" && !loopback {
            return Err("PUBLIC_URL must use https".into());
        }
        Ok(Self {
            pool,
            transport: AsyncSmtpTransport::<Tokio1Executor>::from_url(smtp_url)
                .map_err(|_| "SMTP_URL is not usable")?
                .timeout(Some(Duration::from_secs(10)))
                .build(),
            from: from
                .parse()
                .map_err(|_| "MAIL_FROM must look like Railpass <tickets@example.com>")?,
            site: site.trim_end_matches('/').into(),
        })
    }

    /// Send what is due. A failure is retried with growing pauses for about a day.
    /// Losing the answer after sending can repeat a message, never lose one.
    pub async fn send_due(&self) -> Result<usize, Error> {
        let due: Vec<Due> = sqlx::query_as(
            "WITH work AS (
                UPDATE emails SET attempts=attempts+1,
                    retry_after=clock_timestamp()+least(interval '1 minute'*power(2,attempts),interval '6 hours')
                WHERE id IN (SELECT id FROM emails WHERE sent_at IS NULL AND retry_after<=clock_timestamp()
                      AND created_at>clock_timestamp()-interval '1 day'
                    ORDER BY retry_after LIMIT $1 FOR UPDATE SKIP LOCKED)
                RETURNING *)
             SELECT w.id,w.owner_id,w.kind,w.booking_id,w.waitlist_id,a.email,a.display_name
             FROM work w JOIN accounts a USING (owner_id)",
        )
        .bind(BATCH)
        .fetch_all(&self.pool)
        .await?;
        let count = due.len();
        for message in due {
            match self.send(&message).await {
                Ok(()) => {
                    sqlx::query("UPDATE emails SET sent_at=clock_timestamp() WHERE id=$1")
                        .bind(message.id)
                        .execute(&self.pool)
                        .await?;
                }
                // The server's answer can repeat the address, so record only the kind.
                Err(error) => {
                    tracing::warn!(id=%message.id, kind=message.kind, error, "email not sent")
                }
            }
        }
        Ok(count)
    }

    async fn send(&self, due: &Due) -> Result<(), &'static str> {
        let Some(letter) = self.letter(due).await.map_err(|_| "could not be written")? else {
            return Ok(());
        };
        let to: Mailbox = Mailbox::new(
            Some(due.display_name.clone()),
            due.email.parse().map_err(|_| "unusable address")?,
        );
        let domain = self.from.email.domain();
        let message = Message::builder()
            .from(self.from.clone())
            .to(to)
            .subject(letter.subject.clone())
            .message_id(Some(format!("<{}@{domain}>", due.id)))
            .multipart(MultiPart::alternative_plain_html(
                letter.plain(),
                letter.html(),
            ))
            .map_err(|_| "could not be built")?;
        self.transport.send(message).await.map_err(|error| {
            if error.is_permanent() {
                "refused"
            } else {
                "not delivered"
            }
        })?;
        Ok(())
    }

    async fn link(&self, due: &Due, purpose: &str, lifetime: &str) -> Result<String, sqlx::Error> {
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        sqlx::query("INSERT INTO email_links VALUES($1,$2,$3,$4,clock_timestamp()+$5::interval)")
            .bind(Sha256::digest(token.as_bytes()).to_vec())
            .bind(due.owner_id)
            .bind(purpose)
            .bind(&due.email)
            .bind(lifetime)
            .execute(&self.pool)
            .await?;
        // After the #, browsers keep it out of requests, logs and referrers.
        let page = if purpose == "reset" {
            "new-password"
        } else {
            "confirm-email"
        };
        Ok(format!("{}/{page}#{token}", self.site))
    }

    async fn letter(&self, due: &Due) -> Result<Option<Letter>, sqlx::Error> {
        let trips = format!("{}/trips", self.site);
        if due.kind == "confirm" {
            return Ok(Some(Letter {
                subject: "Confirm your email address".into(),
                lines: vec!["Confirm this address to book seats and get your tickets by email.".into()],
                button: ("Confirm email address", self.link(due, "confirm", "1 day").await?),
                after: vec!["The link works for 24 hours. If you did not create a Railpass account, ignore this email.".into()],
            }));
        }
        if due.kind == "reset" {
            return Ok(Some(Letter {
                subject: "Choose a new password".into(),
                lines: vec!["Someone asked to reset the password for this Railpass account.".into()],
                button: ("Choose a new password", self.link(due, "reset", "30 minutes").await?),
                after: vec!["The link works once, for 30 minutes. If this was not you, ignore this email. Your password stays the same.".into()],
            }));
        }
        let trip: Option<Trip> = sqlx::query_as(
            "SELECT b.state,r.service_code,r.service_name,coalesce(sa.name,a.station_code,'your boarding stop') AS origin,
                coalesce(sz.name,z.station_code,'your destination') AS destination,a.departure_at AS departs,
                coalesce(z.arrival_at,z.departure_at) AS arrives,t.travel_class,b.pnr,b.fare_minor,
                CASE WHEN p.state IN ('REFUND_PENDING','REFUNDED') THEN coalesce(p.refund_minor,p.amount_minor) ELSE 0 END AS refund_minor,
                b.expires_at,
                ARRAY(SELECT full_name FROM booking_passengers WHERE booking_id=b.id ORDER BY position) AS people,
                ARRAY(SELECT bs.seat_no FROM booking_seats bs JOIN seats s USING (run_id,seat_no)
                      WHERE bs.booking_id=b.id AND (s.rac_berth IS NOT NULL)=b.shared_berth ORDER BY bs.seat_no) AS seats
             FROM (SELECT run_id,from_stop,to_stop,travel_class FROM bookings WHERE id=$1
                   UNION ALL SELECT run_id,from_stop,to_stop,travel_class FROM waitlist_entries WHERE id=$2) t
             JOIN train_runs r ON r.id=t.run_id
             LEFT JOIN run_stops a ON a.run_id=t.run_id AND a.stop_index=t.from_stop
             LEFT JOIN run_stops z ON z.run_id=t.run_id AND z.stop_index=t.to_stop
             LEFT JOIN stations sa ON sa.code=a.station_code LEFT JOIN stations sz ON sz.code=z.station_code
             LEFT JOIN bookings b ON b.id=$1 LEFT JOIN payments p ON p.booking_id=b.id",
        )
        .bind(due.booking_id)
        .bind(due.waitlist_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(trip) = trip else { return Ok(None) };
        // The booking may have moved on while the message waited to be sent.
        let still = match due.kind.as_str() {
            "ticket" | "upgraded" => Some("CONFIRMED"),
            "offer" => Some("HELD"),
            _ => None,
        };
        if still.is_some() && still != trip.state.as_deref() {
            return Ok(None);
        }
        let route = format!("{} to {}", trip.origin, trip.destination);
        let page = match due.booking_id {
            Some(id) => format!("{}/trip/{id}", self.site),
            None => self.site.clone(),
        };
        let mut lines = vec![trip.train(), trip.times()];
        let letter = match due.kind.as_str() {
            "ticket" | "upgraded" => {
                lines.insert(
                    0,
                    format!("PNR {}", trip.pnr.as_deref().unwrap_or("not issued")),
                );
                for (i, seat) in trip.seats.iter().enumerate() {
                    let name = trip.people.get(i).map_or("Passenger", String::as_str);
                    lines.push(format!("{name}: {}", berth(*seat)));
                }
                if let Some(fare) = trip.fare_minor {
                    lines.push(format!("Total fare {}", rupees(fare)));
                }
                Letter {
                    subject: if due.kind == "ticket" {
                        format!("Your ticket, {route}")
                    } else {
                        format!("Your berths have changed, {route}")
                    },
                    lines,
                    button: ("View ticket", page),
                    after: vec![NOT_A_TICKET.into()],
                }
            }
            "cancelled" => {
                lines.push(match trip.refund_minor {
                    Some(refund) if refund > 0 => match trip.fare_minor {
                        Some(paid) if paid > refund => {
                            format!(
                                "Refund: {} of {}. It is on its way.",
                                rupees(refund),
                                rupees(paid)
                            )
                        }
                        _ => format!("Refund: {}. It is on its way.", rupees(refund)),
                    },
                    _ => "No refund is due under the cancellation rules.".into(),
                });
                Letter {
                    subject: format!("Trip cancelled, {route}"),
                    lines,
                    button: ("View trip", page),
                    after: vec![],
                }
            }
            "offer" => {
                // Too late to act on, so sending it would only disappoint.
                let Some(until) = trip.expires_at.filter(|at| *at > Utc::now()) else {
                    return Ok(None);
                };
                lines.insert(0, format!("Pay by {} to keep your seats.", clock(until)));
                Letter {
                    subject: format!("Seats are waiting for you, {route}"),
                    lines,
                    button: ("Pay for these seats", page),
                    after: vec!["After that they go to the next passenger.".into()],
                }
            }
            _ => Letter {
                subject: format!("Your waiting request has ended, {route}"),
                lines: {
                    lines.push("No more seats came free before the passenger list was final. You were not charged for this request.".into());
                    lines
                },
                button: (
                    "Find another train",
                    if due.booking_id.is_some() {
                        trips
                    } else {
                        self.site.clone()
                    },
                ),
                after: vec![],
            },
        };
        Ok(Some(letter))
    }
}

impl Trip {
    fn train(&self) -> String {
        let name = self.service_name.as_deref().unwrap_or("Train");
        format!(
            "{name} ({}), class {}",
            self.service_code, self.travel_class
        )
    }

    fn times(&self) -> String {
        let at = |time: Option<DateTime<Utc>>| time.map_or("time not set".into(), clock);
        format!(
            "{}, {} to {}, {}",
            self.origin,
            at(self.departs),
            self.destination,
            at(self.arrives)
        )
    }
}

fn clock(at: DateTime<Utc>) -> String {
    let india = FixedOffset::east_opt(19800).expect("valid offset");
    at.with_timezone(&india)
        .format("%a %-d %b, %H:%M")
        .to_string()
}

fn rupees(minor: i64) -> String {
    if minor % 100 == 0 {
        format!("₹{}", minor / 100)
    } else {
        format!("₹{}.{:02}", minor / 100, minor % 100)
    }
}

/// Timetabled trains number berths by class, coach and berth, so 103041 is S3-41.
fn berth(seat: i32) -> String {
    match "SBMAHCEDF".chars().nth((seat / 100_000 - 1) as usize) {
        Some(coach) if seat >= 100_000 => {
            format!("{coach}{}-{}", seat / 1000 % 100, seat % 1000)
        }
        _ => format!("seat {seat}"),
    }
}

/// Passenger and train names are typed by people, so none may become markup.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

impl Letter {
    fn plain(&self) -> String {
        let mut parts = vec![self.lines.join("\n")];
        parts.push(format!("{}:\n{}", self.button.0, self.button.1));
        parts.extend(self.after.iter().cloned());
        parts.join("\n\n") + "\n"
    }

    fn html(&self) -> String {
        let paragraphs = |lines: &[String]| -> String {
            let one = |line: &String| format!("<p style=\"margin:0 0 10px\">{}</p>", escape(line));
            lines.iter().map(one).collect()
        };
        format!(
            "<!doctype html><html lang=\"en\"><body style=\"margin:0;background:#e9f0f7;color:#10243f;\
             font:16px/1.5 Arial,sans-serif\"><div style=\"background:#0f2d55;border-bottom:8px solid #e3b400;\
             padding:22px 24px;color:#fff;font-weight:bold;font-size:22px\">Railpass</div>\
             <div style=\"max-width:560px;margin:24px auto;background:#fff;border-radius:12px;padding:24px\">\
             <h1 style=\"font-size:22px;line-height:1.25;margin:0 0 16px\">{}</h1>{}\
             <p style=\"margin:20px 0\"><a href=\"{}\" style=\"display:inline-block;background:#173f73;color:#fff;\
             padding:12px 20px;border-radius:6px;text-decoration:none;font-weight:bold\">{}</a></p>{}</div></body></html>",
            escape(&self.subject),
            paragraphs(&self.lines),
            escape(&self.button.1),
            self.button.0,
            paragraphs(&self.after),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn settings_refuse_to_expose_the_password_or_the_links() {
        let pool = PgPool::connect_lazy("postgres://localhost/unused").unwrap();
        let make = |smtp, site| Mailer::new(pool.clone(), smtp, "Railpass <a@example.com>", site);
        assert!(make("smtps://u:p@mail.example.com", "https://rail.example.com").is_ok());
        assert!(
            make(
                "smtp://mail.example.com:587?tls=required",
                "https://rail.example.com"
            )
            .is_ok()
        );
        assert!(make("smtp://127.0.0.1:1025", "http://127.0.0.1:8080").is_ok());
        assert!(make("smtp://u:p@mail.example.com", "https://rail.example.com").is_err());
        assert!(
            make(
                "smtp://mail.example.com?tls=opportunistic",
                "https://rail.example.com"
            )
            .is_err()
        );
        assert!(make("smtps://mail.example.com", "http://rail.example.com").is_err());
        assert!(Mailer::new(pool, "smtp://127.0.0.1", "nobody", "http://localhost").is_err());
    }

    #[test]
    fn names_never_become_markup_and_berths_read_like_a_ticket() {
        let letter = Letter {
            subject: "Ticket".into(),
            lines: vec!["<img src=x> & \"friends\"".into()],
            button: ("View", "https://rail.example.com/#a".into()),
            after: vec![],
        };
        assert!(!letter.html().contains("<img"));
        assert!(letter.plain().contains("<img src=x>"));
        assert_eq!(berth(103_041), "S3-41");
        assert_eq!(berth(7), "seat 7");
        assert_eq!(rupees(141_050), "₹1410.50");
    }
}
