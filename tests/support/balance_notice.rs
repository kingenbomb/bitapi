use super::*;
use bit_api::balance_notice::dispatch;

#[tokio::test]
async fn balance_notice_requires_verification_and_only_sends_once_until_recovery() {
    let (s, mut inbox) = mail_site().await;
    let path = "me/balance-notice";
    let url = format!("{}/api/{path}", s.root);
    let address = "notices@example.org";
    let original = s.get("me").await;
    let initial = s.get(path).await;
    assert_eq!(initial["enabled"], false);
    assert_eq!(initial["default_threshold"], 20.);
    assert!(initial["threshold"].is_null());
    assert_eq!(initial["can_email"], true);
    let save = |enabled: bool, threshold: Value| {
        s.client
            .put(&url)
            .bearer_auth(&s.admin)
            .json(&json!({"enabled":enabled,"threshold":threshold}))
            .send()
    };
    assert_eq!(save(true, json!(-1)).await.unwrap().status(), 400);
    assert_eq!(
        value(save(true, Value::Null).await.unwrap()).await["enabled"],
        true
    );
    dispatch(&s.app).await.unwrap();
    assert!(inbox.try_recv().is_err());

    s.post("me/balance-notice/send", json!({"email":address}))
        .await;
    let message = inbox.recv().await.unwrap();
    let code = message
        .split("test-verification ")
        .nth(1)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .trim();
    let verify = |email: &str| {
        s.client
            .post(format!("{url}/verify"))
            .bearer_auth(&s.admin)
            .json(&json!({"email":email, "code":code}))
            .send()
    };
    assert_eq!(verify("other@example.org").await.unwrap().status(), 400);
    assert_eq!(
        value(verify(address).await.unwrap()).await["email"],
        address
    );
    assert_eq!(verify(address).await.unwrap().status(), 400);
    let me = s.get("me").await;
    assert_eq!(me["email"], original["email"]);
    assert_eq!(me["email_verified"], original["email_verified"]);
    assert_eq!(me["balance"], original["balance"]);

    let (a, b) = tokio::join!(dispatch(&s.app), dispatch(&s.app));
    a.unwrap();
    b.unwrap();
    assert!(inbox.try_recv().unwrap().contains(address));
    dispatch(&s.app).await.unwrap();
    assert!(inbox.try_recv().is_err());

    // Account balance equals the threshold, which clears the previous alert.
    value(save(true, me["balance"].clone()).await.unwrap()).await;
    dispatch(&s.app).await.unwrap();
    assert!(inbox.try_recv().is_err());
    value(save(true, Value::Null).await.unwrap()).await;
    dispatch(&s.app).await.unwrap();
    assert!(inbox.try_recv().unwrap().contains(address));
    value(save(false, Value::Null).await.unwrap()).await;
    dispatch(&s.app).await.unwrap();
    assert!(inbox.try_recv().is_err());
    let removed = value(
        s.client
            .delete(format!("{url}/email"))
            .bearer_auth(&s.admin)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(removed["email"], "");
    value(save(true, Value::Null).await.unwrap()).await;
    dispatch(&s.app).await.unwrap();
    assert!(inbox.try_recv().is_err());
}
