//! An e-mail `-join`/`-leave` is authorised by an unauthenticated envelope
//! sender. Under the `open` policies it acts at once only for an address the
//! system already verified; any other mailbox gets the confirmation token
//! (security finding F-19), and the hourly per-address cooldown applies to
//! `open` lists too.
use listmngr_core::{MemberRole, SubscriptionMode};
use listmngr_db::{
    Database, NewList, NewMember,
    mail_queue::{NewMessage, Queue},
};

const LIST: &str = "dev.example.invalid";

async fn fixture() -> Database {
    let db = Database::connect("sqlite::memory:", 1).await.unwrap();
    db.migrate().await.unwrap();
    db.domains()
        .create("example.invalid", "", None)
        .await
        .unwrap();
    let list = db
        .lists()
        .create(NewList {
            list_id: LIST.parse().unwrap(),
            display_name: "Dev".into(),
            style: "legacy-default".into(),
        })
        .await
        .unwrap();
    db.lists()
        .update(
            &list.id,
            &serde_json::json!({"subscription_policy": "open", "unsubscription_policy": "open"}),
        )
        .await
        .unwrap();
    db
}

async fn add_member(db: &Database, email: &str) {
    db.members()
        .create(NewMember {
            list_id: LIST.parse().unwrap(),
            email: email.into(),
            display_name: String::new(),
            role: MemberRole::Member,
            subscription_mode: SubscriptionMode::AsAddress,
        })
        .await
        .unwrap();
}

/// Run one e-mail command from `sender` through the `in` queue.
async fn command(db: &Database, sender: &str, kind: &str, now: i64) {
    db.mail_queue()
        .enqueue(
            NewMessage {
                raw: format!("From: {sender}\r\n\r\n{kind}\r\n").into_bytes(),
                external_id: format!("<{}@example.invalid>", uuid::Uuid::now_v7()),
                context: serde_json::json!({"list_id": LIST, "envelope_sender": sender, "subscription_command": kind}).to_string(),
                queue: Queue::In,
                max_attempts: 5,
            },
            now,
        )
        .await
        .unwrap();
    let lease = db
        .mail_queue()
        .claim(Queue::In, "test", now + 1, 30_000)
        .await
        .unwrap()
        .unwrap();
    db.workflows()
        .request_from_lease(&lease, now + 2)
        .await
        .unwrap();
}

async fn count(db: &Database, query: &str) -> i64 {
    sqlx::query_scalar(query)
        .fetch_one(db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_forged_leave_or_join_under_open_policy_waits_for_the_mailbox() {
    let db = fixture().await;
    add_member(&db, "victim@example.invalid").await;
    let now = chrono::Utc::now().timestamp_millis();
    // The address was never verified: the forged envelope sender proves nothing.
    command(&db, "victim@example.invalid", "leave", now).await;
    assert_eq!(count(&db, "SELECT COUNT(*) FROM members").await, 1);
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM subscription_workflows WHERE state='pending_confirmation'"
        )
        .await,
        1,
        "the mailbox gets a confirmation token instead"
    );
    // The cooldown holds for an open list: a second command makes no new request.
    command(&db, "victim@example.invalid", "leave", now + 10).await;
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM subscription_workflows").await,
        1
    );
    command(&db, "stranger@example.invalid", "join", now + 20).await;
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM members").await,
        1,
        "an unverified mailbox is not subscribed by a bare envelope sender"
    );
}

#[tokio::test]
async fn a_verified_address_still_joins_and_leaves_at_once() {
    let db = fixture().await;
    add_member(&db, "reader@example.invalid").await;
    sqlx::query("UPDATE addresses SET verified_on='2026-01-01T00:00:00+00:00'")
        .execute(db.pool())
        .await
        .unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    command(&db, "reader@example.invalid", "leave", now).await;
    assert_eq!(count(&db, "SELECT COUNT(*) FROM members").await, 0);
    // The hourly cooldown applies to open lists too: the join is sent after it.
    command(&db, "reader@example.invalid", "join", now + 3_700_000).await;
    assert_eq!(count(&db, "SELECT COUNT(*) FROM members").await, 1);
}

/// The public request route (the unauthenticated API and the web form) proves
/// the mailbox no more than an envelope sender does: under `open` an
/// unverified address gets the confirmation token and the cooldown, and only
/// a verified one changes the roster at once (Mailman verifies an address
/// before any policy applies).
#[tokio::test]
async fn a_public_request_under_open_policy_waits_for_an_unverified_mailbox() {
    use listmngr_db::workflows::SubscriptionAction;
    let db = fixture().await;
    let list: listmngr_core::ListId = LIST.parse().unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    db.workflows()
        .request(
            &list,
            "stranger@example.invalid",
            SubscriptionAction::Join,
            now,
        )
        .await
        .unwrap();
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM members").await,
        0,
        "a stranger's address is not subscribed by whoever typed it"
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM subscription_workflows WHERE state='pending_confirmation'"
        )
        .await,
        1
    );
    db.workflows()
        .request(
            &list,
            "stranger@example.invalid",
            SubscriptionAction::Join,
            now + 10,
        )
        .await
        .unwrap();
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM subscription_workflows").await,
        1,
        "the hourly cooldown holds for the public route too"
    );

    add_member(&db, "victim@example.invalid").await;
    db.workflows()
        .request(
            &list,
            "victim@example.invalid",
            SubscriptionAction::Leave,
            now + 20,
        )
        .await
        .unwrap();
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM members").await,
        1,
        "nor is an unverified member removed"
    );

    add_member(&db, "reader@example.invalid").await;
    sqlx::query("UPDATE addresses SET verified_on='2026-01-01T00:00:00+00:00' WHERE email='reader@example.invalid'")
        .execute(db.pool())
        .await
        .unwrap();
    db.workflows()
        .request(
            &list,
            "reader@example.invalid",
            SubscriptionAction::Leave,
            now + 30,
        )
        .await
        .unwrap();
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM members").await,
        1,
        "a verified address still leaves at once"
    );
}
