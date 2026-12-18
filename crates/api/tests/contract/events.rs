//! Events: the client event stream over the transactional outbox.

use crate::common::{Api, BoxError, CLIENT};

pub async fn stream(api: &Api) -> Result<(), BoxError> {
    // Entries have posted by now, so the stream is non-empty and in order.
    let page = expect!(api.get("/v1/events?limit=100", CLIENT).await?, 200);
    let items = page.body["items"].as_array().ok_or("items is an array")?;
    assert!(!items.is_empty(), "the stream has events");
    // Cursors strictly increase; every event carries an id, type, entry and
    // accounts.
    let mut last = -1i64;
    for item in items {
        let cursor = item["cursor"].as_i64().ok_or("cursor is an integer")?;
        assert!(cursor > last, "cursors increase");
        last = cursor;
        assert!(item["event_id"].is_string(), "an event id");
        assert!(item["type"].is_string(), "a type");
        assert!(item["entry"].is_string(), "an entry");
        assert!(item["accounts"].is_array(), "accounts");
    }

    // A short page carries a next_cursor to resume from; the next page is
    // strictly after it.
    let first = expect!(api.get("/v1/events?limit=2", CLIENT).await?, 200);
    let next = first.body["next_cursor"].as_i64().ok_or("a next cursor")?;
    let second = expect!(
        api.get(&format!("/v1/events?after={next}&limit=2"), CLIENT)
            .await?,
        200
    );
    if let Some(event) = second.body["items"].as_array().and_then(|a| a.first()) {
        assert!(
            event["cursor"].as_i64().unwrap_or(0) > next,
            "the next page is after the cursor"
        );
    }

    // The per-account filter returns only events that touched the account,
    // still in commit order.
    let account = items[0]["accounts"][0]
        .as_str()
        .ok_or("an account on the first event")?
        .to_owned();
    let filtered = expect!(
        api.get(&format!("/v1/events?account={account}"), CLIENT)
            .await?,
        200
    );
    for item in filtered.body["items"].as_array().ok_or("items")? {
        let accounts = item["accounts"].as_array().ok_or("accounts")?;
        assert!(
            accounts
                .iter()
                .any(|a| a.as_str() == Some(account.as_str())),
            "every filtered event touches the account"
        );
    }
    Ok(())
}
