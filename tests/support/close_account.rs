mod close_account_tests {
    use super::*;

    async fn customer() -> (TestSite, String) {
        let s = TestSite::new().await;
        s.app.db.run(|c| db::write(c, |tx| {
            tx.execute("INSERT INTO users(email,password_hash,group_id,aff_code,created_at,display_name,avatar)
                SELECT 'close@example.org',password_hash,group_id,'C12345',created_at,'demo','avatar' FROM users WHERE id=1", [])?;
            tx.execute("INSERT INTO api_keys(user_id,key,name) VALUES(2,'sk-test-close','fixture')", [])?;
            tx.execute("INSERT INTO user_preferences(user_id,login_email) VALUES(2,1)", [])?;
            tx.execute("INSERT INTO usage_logs(user_id,model,input_tokens) VALUES(2,'fixture',42)", [])?;
            Ok(())
        })).await.unwrap();
        let sign = value(
            s.client
                .post(format!("{}/api/login", s.root))
                .json(&json!({"email":"close@example.org","password":"only-test-pass"}))
                .send()
                .await
                .unwrap(),
        )
        .await;
        (s, sign["token"].as_str().unwrap().to_owned())
    }

    fn request(s: &TestSite, token: &str) -> reqwest::RequestBuilder {
        s.client
            .post(format!("{}/api/me/close", s.root))
            .bearer_auth(token)
    }
    fn confirmed(s: &TestSite, token: &str) -> reqwest::RequestBuilder {
        request(s, token).json(&json!({"confirm":"删除账户","password":"only-test-pass"}))
    }

    #[tokio::test]
    async fn close_account_requires_reauthentication_and_preserves_financial_history() {
        let (s, token) = customer().await;
        assert_eq!(confirmed(&s, &s.admin).send().await.unwrap().status(), 403);
        for body in [
            json!({"password":"only-test-pass"}),
            json!({"confirm":"删除账户","password":"wrong"}),
        ] {
            assert_eq!(
                request(&s, &token)
                    .json(&body)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                400
            );
        }
        s.post("admin/users/2/balance", json!({"amount":0.25}))
            .await;
        assert_eq!(confirmed(&s, &token).send().await.unwrap().status(), 409);
        s.post("admin/users/2/balance", json!({"amount":-0.25}))
            .await;
        s.app
            .db
            .run(|c| {
                c.execute(
                    "UPDATE users SET totp_secret='JBSWY3DPEHPK3PXP' WHERE id=2",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(confirmed(&s, &token).send().await.unwrap().status(), 400);
        s.app
            .db
            .run(|c| {
                c.execute("UPDATE users SET totp_secret=NULL WHERE id=2", [])?;
                Ok(())
            })
            .await
            .unwrap();
        let second = value(
            s.client
                .post(format!("{}/api/login", s.root))
                .json(&json!({"email":"close@example.org","password":"only-test-pass"}))
                .send()
                .await
                .unwrap(),
        )
        .await;
        let closed = confirmed(&s, &token).send().await.unwrap();
        assert!(
            closed
                .headers()
                .get_all("set-cookie")
                .iter()
                .any(|v| v.to_str().unwrap().starts_with("bitapi_session=;"))
        );
        assert_eq!(value(closed).await["ok"], true);
        for session in [token.as_str(), second["token"].as_str().unwrap()] {
            assert_eq!(
                s.client
                    .get(format!("{}/api/me", s.root))
                    .bearer_auth(session)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                401
            );
        }
        assert_eq!(
            s.client
                .patch(format!("{}/api/admin/users/2", s.root))
                .bearer_auth(&s.admin)
                .json(&json!({"status":"active"}))
                .send()
                .await
                .unwrap()
                .status(),
            409
        );
        s.app.db.run(|c| {
            let user = db::one(c,"SELECT status,email,password_hash,avatar,display_name FROM users WHERE id=2", [])?;
            assert_eq!(user["status"],"deleted");
            assert_ne!(user["email"],"close@example.org");
            assert_eq!(user["password_hash"],"");
            assert!(user["avatar"].is_null() && user["display_name"].is_null());
            assert_eq!(db::scalar(c,"SELECT count(*) FROM api_keys WHERE user_id=2",[])?,0);
            assert_eq!(db::scalar(c,"SELECT count(*) FROM user_preferences WHERE user_id=2",[])?,0);
            assert_eq!(db::scalar(c,"SELECT count(*) FROM personal_sessions WHERE user_id=2 AND revoked_at IS NULL",[])?,0);
            assert_eq!(db::scalar(c,"SELECT count(*) FROM credit_ledger WHERE user_id=2",[])?,2);
            assert_eq!(db::scalar(c,"SELECT input_tokens FROM usage_logs WHERE user_id=2",[])?,42);
            assert_eq!(db::scalar(c,"SELECT count(*) FROM api_keys WHERE user_id=1",[])?,1);
            Ok(())
        }).await.unwrap();
        assert_eq!(s.get("me").await["email"], "admin@example.org");
    }

    #[tokio::test]
    async fn close_account_blocks_unsettled_calls_and_live_shared_credentials() {
        let (s, token) = customer().await;
        s.app.db.run(|c| {
            c.execute("INSERT INTO wallet_holds(user_id,request_id,model,policy,quote,created_at,units,
                estimate,reserved,gift_reserved,key_reserved,state) VALUES(2,'pending-test','fixture','free','{}',1,1,0,0,0,0,'held')", [])?;
            Ok(())
        }).await.unwrap();
        assert_eq!(confirmed(&s, &token).send().await.unwrap().status(), 409);
        s.app.db.run(|c| {
            c.execute("UPDATE wallet_holds SET state='released',released_at=1 WHERE user_id=2", [])?;
            c.execute("INSERT INTO accounts(channel,identity,secret,status,meta) VALUES('demo','fixture','test','active',?)", [json!({"shared_by":2}).to_string()])?;
            Ok(())
        }).await.unwrap();
        assert_eq!(confirmed(&s, &token).send().await.unwrap().status(), 409);
        s.app
            .db
            .run(|c| {
                assert_eq!(
                    db::scalar(c, "SELECT count(*) FROM api_keys WHERE user_id=2", [])?,
                    1
                );
                c.execute(
                    "UPDATE accounts SET status='dead',secret=NULL WHERE identity='fixture'",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            value(confirmed(&s, &token).send().await.unwrap()).await["ok"],
            true
        );
    }
}
