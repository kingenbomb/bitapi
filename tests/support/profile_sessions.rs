use super::{TestSite, db, json, value};

#[test]
fn profile_upgrade_preserves_existing_devices_and_mail_preferences() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile.db");
    drop(db::Db::open(&path, "test").unwrap());
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "ALTER TABLE personal_sessions DROP COLUMN login_method;
             ALTER TABLE personal_sessions DROP COLUMN last_active_at;
             INSERT INTO personal_sessions(sid,user_id,device,issued_at,expires_at) VALUES('old',1,'Firefox',10,500);
             ALTER TABLE user_preferences DROP COLUMN balance_enabled;
             ALTER TABLE user_preferences DROP COLUMN balance_threshold;
             ALTER TABLE user_preferences DROP COLUMN balance_email;
             ALTER TABLE user_preferences DROP COLUMN balance_verification;
             ALTER TABLE user_preferences DROP COLUMN balance_sent;
             ALTER TABLE user_preferences DROP COLUMN balance_retry_at;
             INSERT INTO user_preferences(user_id,login_email) VALUES(1,1);",
        ).unwrap();
    }
    drop(db::Db::open(&path, "test").unwrap());
    let c = rusqlite::Connection::open(&path).unwrap();
    let device: String = c.query_row(
        "SELECT device FROM personal_sessions WHERE sid='old' AND login_method IS NULL AND last_active_at IS NULL",
        [], |r| r.get(0),
    ).unwrap();
    assert_eq!(device, "Firefox");
    let login_email: i64 = c
        .query_row(
            "SELECT login_email FROM user_preferences WHERE user_id=1 AND balance_enabled=0
         AND balance_email IS NULL AND balance_threshold IS NULL AND balance_verification IS NULL
         AND balance_sent=0 AND balance_retry_at=0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(login_email, 1);
}

#[tokio::test]
async fn device_list_and_revocation_are_scoped_to_the_current_user() {
    let s = TestSite::new().await;
    let list = format!("{}/api/me/sessions", s.root);
    let second = value(
        s.client
            .post(format!("{}/api/login", s.root))
            .header(
                "user-agent",
                "Mozilla/5.0 (Windows NT 10.0) Chrome/122.0 Safari/537.36",
            )
            .json(&json!({"email":"admin@example.org","password":"only-test-pass"}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let other = second["token"].as_str().unwrap();
    s.app.db.run(|c| {
        let at = bit_api::now();
        c.execute("INSERT INTO users(id,email,password_hash,aff_code) VALUES(2,'second@example.org','fixture','other')", [])?;
        c.execute(
            "INSERT INTO personal_sessions(sid,user_id,device,issued_at,expires_at)
             VALUES('legacy',1,'old',?,?),('expired',1,'old',?,?),('foreign',2,'old',?,?)",
            [at-50, at+500, at-500, at-1, at-50, at+500],
        )?;
        Ok(())
    }).await.unwrap();
    let initial = s.get("me/sessions").await;
    let items = initial["sessions"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["current"], true);
    assert!(items.iter().skip(1).all(|item| item["current"] == false));
    let browser = items
        .iter()
        .find(|r| r["device"] == "Chrome · Windows")
        .unwrap();
    assert_eq!(browser["login_method"], "密码");
    assert_eq!(browser["ip"], "127.0.0.1");
    assert_eq!(browser["last_active_at"], browser["issued_at"]);
    let old = items.iter().find(|r| r["sid"] == "legacy").unwrap();
    assert!(
        old["login_method"].is_null() && old["ip"].is_null() && old["last_active_at"].is_null()
    );

    let revoke = |sid: &str| {
        s.client
            .delete(format!("{list}/{sid}"))
            .bearer_auth(&s.admin)
            .send()
    };
    assert_eq!(
        revoke(items[0]["sid"].as_str().unwrap())
            .await
            .unwrap()
            .status(),
        400
    );
    for hidden in ["foreign", "expired"] {
        assert_eq!(revoke(hidden).await.unwrap().status(), 404);
    }
    assert_eq!(value(revoke("legacy").await.unwrap()).await["revoked"], 1);
    assert_eq!(
        s.get("me/sessions").await["sessions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(value(revoke("others").await.unwrap()).await["revoked"], 1);
    assert_eq!(value(revoke("others").await.unwrap()).await["revoked"], 0);
    assert_eq!(
        s.client
            .get(&list)
            .bearer_auth(other)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let last = s.get("me/sessions").await;
    assert_eq!(last["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(last["sessions"][0]["sid"], items[0]["sid"]);
    s.app.db.run(|c| {
        assert_eq!(db::scalar(c, "SELECT count(*) FROM personal_sessions WHERE sid IN ('foreign','expired') AND revoked_at IS NULL", [])?, 2);
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn profile_password_change_clears_cookies_and_revokes_sessions() {
    let s = TestSite::new().await;
    let change = |pw: &str| {
        s.client
            .post(format!("{}/api/me/password", s.root))
            .bearer_auth(&s.admin)
            .json(&json!({"old_password":"only-test-pass","new_password":pw}))
            .send()
    };
    assert_eq!(change("测试密码123").await.unwrap().status(), 400);
    let changed = change("测试密码1234").await.unwrap();
    assert_eq!(changed.status(), 200);
    for name in ["bitapi_session", "bitapi_csrf"] {
        assert!(changed.headers().get_all("set-cookie").iter().any(|h| {
            let cookie = h.to_str().unwrap();
            cookie.starts_with(&format!("{name}=;")) && cookie.contains("Max-Age=0;")
        }));
    }
    assert_eq!(
        s.client
            .get(format!("{}/api/me", s.root))
            .bearer_auth(&s.admin)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert!(
        s.post(
            "login",
            json!({"email":"admin@example.org","password":"测试密码1234"})
        )
        .await["token"]
            .is_string()
    );
}
