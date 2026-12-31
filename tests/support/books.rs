use super::{StatusCode, TestSite, Value, close, db, json};

const ENTRIES: &str = "admin/books/entries";
const RATES: &str = "admin/books/rates";

async fn financial_state(s: &TestSite) -> [Vec<Value>; 4] {
    s.app
        .db
        .run(|c| {
            Ok([
                db::rows(
                    c,
                    "SELECT id,balance,total_spent FROM users ORDER BY id",
                    [],
                )?,
                db::rows(c, "SELECT * FROM credit_ledger ORDER BY id", [])?,
                db::rows(c, "SELECT * FROM orders ORDER BY id", [])?,
                db::rows(c, "SELECT * FROM redeem_codes ORDER BY id", [])?,
            ])
        })
        .await
        .unwrap()
}

async fn reject(s: &TestSite, path: &str, body: Value, status: StatusCode) {
    let response = s
        .client
        .post(format!("{}/api/{path}", s.root))
        .bearer_auth(&s.admin)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), status, "{path}: {body}");
}

#[tokio::test]
async fn manual_cash_flow_freezes_fees_and_voids_once_without_touching_wallets() {
    let s = TestSite::new().await;
    let original = financial_state(&s).await;
    let mut rate = json!({"platform":"vendor","method":"card","effective_at":100,
        "bps":100,"fixed_fen":3,"idem_key":"vendor-card"});
    let first = s.post(RATES, rate.clone()).await;
    let again = s.post(RATES, rate.clone()).await;
    assert_eq!(again["id"], first["id"]);
    assert_eq!(again["replayed"], true);
    rate["bps"] = json!(200);
    reject(&s, RATES, rate.clone(), StatusCode::CONFLICT).await;

    let mut purchase = json!({"kind":"purchase","platform":"vendor","method":"card",
        "amount_fen":6050,"units":120,"group_name":"上游 A","multiplier":1.5,
        "note":"含平台手续费","occurred_at":101,"idem_key":"buy-1"});
    let saved = s.post(ENTRIES, purchase.clone()).await;
    assert_eq!(saved["replayed"], false);
    assert_eq!(saved["fee_fen"], 64); // 60.5 rounded to 61, plus 3.
    let id = saved["id"].as_i64().unwrap();
    rate["idem_key"] = json!("vendor-card-revised");
    s.post(RATES, rate).await;
    let retry = s.post(ENTRIES, purchase.clone()).await;
    assert_eq!(retry["id"], id);
    assert_eq!(retry["replayed"], true);
    assert_eq!(retry["fee_fen"], 64);
    purchase["amount_fen"] = json!(6051);
    reject(&s, ENTRIES, purchase, StatusCode::CONFLICT).await;

    s.post(
        ENTRIES,
        json!({"kind":"sale","platform":"offline","method":"transfer",
        "amount_fen":10000,"fee_fen":5,"units":100,"occurred_at":102,"idem_key":"wire-1"}),
    )
    .await;
    s.post(
        ENTRIES,
        json!({"kind":"expense","platform":"vendor","method":"card",
        "amount_fen":100,"fee_fen":0,"occurred_at":103,"idem_key":"expense-1"}),
    )
    .await;
    s.post(
        ENTRIES,
        json!({"kind":"refund","platform":"offline","method":"transfer",
        "amount_fen":500,"occurred_at":104,"idem_key":"refund-1"}),
    )
    .await;

    let report = s.get("admin/books").await;
    assert_eq!(report["total"], 4);
    assert_eq!(report["rates"].as_array().unwrap().len(), 2);
    let totals = &report["summary"];
    assert_eq!(totals["sale_fen"], 10000);
    assert_eq!(totals["purchase_fen"], 6050);
    assert_eq!(totals["fee_fen"], 69);
    assert_eq!(totals["expense_fen"], 100);
    assert_eq!(totals["refund_fen"], 500);
    assert_eq!(totals["out_fen"], 6719);
    assert_eq!(totals["profit_fen"], 3281);
    let details = s.get("admin/books?platform=vendor&kind=purchase").await;
    assert_eq!(details["total"], 1);
    let row = &details["items"][0];
    assert_eq!(row["id"], id);
    assert_eq!(row["group_name"], "上游 A");
    assert_eq!(row["net_fen"], -6114);
    close(&row["unit_cost_fen"], 76.425);
    assert_eq!(financial_state(&s).await, original);

    let path = format!("{ENTRIES}/{id}/void");
    reject(&s, &path, json!({"reason":"  "}), StatusCode::BAD_REQUEST).await;
    let reason = json!({"reason":"重复登记"});
    assert_eq!(s.post(&path, reason.clone()).await["replayed"], false);
    assert_eq!(s.post(&path, reason).await["replayed"], true);
    reject(&s, &path, json!({"reason":"覆盖"}), StatusCode::CONFLICT).await;
    let after = s.get("admin/books").await;
    assert_eq!(after["total"], 4);
    assert_eq!(after["summary"]["void_count"], 1);
    assert_eq!(after["summary"]["purchase_fen"], 0);
    assert_eq!(after["summary"]["fee_fen"], 5);
    assert_eq!(after["summary"]["profit_fen"], 9395);
    let void = s.get("admin/books?kind=purchase").await;
    assert_eq!(void["summary"]["profit_fen"], 0);
    let row = &void["items"][0];
    assert_eq!(row["state"], "void");
    assert_eq!(row["amount_fen"], 6050);
    assert_eq!(row["fee_fen"], 64);
    assert_eq!(row["net_fen"], 0);
    assert_eq!(row["void_by"], 1);
    assert_eq!(row["void_reason"], "重复登记");
    assert_eq!(financial_state(&s).await, original);
}

#[tokio::test]
async fn orders_use_completed_receipts_and_rates_in_effect_on_completion_across_pages() {
    let s = TestSite::new().await;
    s.app.db.run(|c| db::write(c, |tx| {
        tx.execute(
            "INSERT INTO orders(user_id,out_trade_no,amount,pay_amount,pay_amount_cny,pay_amount_mao,
                pay_merchant_id,provider,payment_trade_no,status,created_at,paid_at,completed_at) VALUES
             (1,'first',99,12.50,12.50,NULL,'shop','alipay','a','completed',1,2,100),
             (1,'second',99,10,10,NULL,'shop','alipay','b','completed',1,2,200),
             (1,'before-rate',99,9,NULL,9,'shop','baipiao','c','completed',1,2,199),
             (1,'converted',99,7,NULL,7,'shop','baipiao','d','completed',1,2,201),
             (1,'mismatch',99,11,12,NULL,'shop','alipay','e','completed',1,2,202),
             (1,'no-trade',99,13,13,NULL,'shop','alipay',NULL,'completed',1,2,203),
             (1,'ambiguous',99,8,8,8,'shop','baipiao','f','completed',1,2,204),
             (1,'internal',99,20,20,NULL,'shop','balance','g','completed',1,2,205),
             (1,'fake',99,21,21,NULL,'shop','mock','h','completed',1,2,206),
             (1,'pending',99,22,22,NULL,'shop','alipay','i','paid',1,2,NULL)", [])?;
        tx.execute(
            "INSERT INTO checkout_quotes(token,user_id,kind,terms,created_at,expires_at,order_id)
             SELECT 'quote',1,'purchase','{}',1,500,id FROM orders WHERE out_trade_no='second'", [])?;
        Ok(())
    })).await.unwrap();
    let original = financial_state(&s).await;
    for rate in [
        json!({"platform":"alipay","method":"order","bps":250,"fixed_fen":3,"effective_at":200,"idem_key":"new"}),
        json!({"platform":"alipay","method":"order","bps":100,"fixed_fen":2,"effective_at":100,"idem_key":"old"}),
        json!({"platform":"baipiao","method":"order","bps":1000,"fixed_fen":4,"effective_at":200,"mao_fen":2.5,"idem_key":"mao"}),
    ] {
        s.post(RATES, rate).await;
    }
    s.post(
        ENTRIES,
        json!({"platform":"alipay","method":"transfer","kind":"sale",
        "amount_fen":300,"units":2,"occurred_at":200,"idem_key":"offline"}),
    )
    .await;
    let orders = s.get("admin/books?kind=order").await;
    let summary = &orders["summary"];
    assert_eq!(orders["total"], 7);
    assert_eq!(summary["order_count"], 3);
    assert_eq!(summary["order_fen"], 2268);
    assert_eq!(summary["fee_fen"], 49);
    assert_eq!(summary["profit_fen"], 2219);
    assert_eq!(summary["unconverted_mao"], 9);
    assert_eq!(summary["unconverted_count"], 1);
    assert_eq!(summary["unverified_count"], 3);
    let order = |number: &str| {
        orders["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["out_trade_no"] == number)
            .unwrap()
    };
    for number in ["mismatch", "no-trade", "ambiguous"] {
        assert_eq!(order(number)["state"], "unverified");
        assert_eq!(order(number)["net_fen"], 0);
    }
    assert_eq!(order("before-rate")["state"], "unconverted");
    assert_eq!(order("converted")["amount_fen"], 18);
    assert_eq!(order("converted")["fee_fen"], 6);
    assert_eq!(order("first")["order_kind"], "recharge");
    assert_eq!(order("first")["fee_fen"], 15);
    assert_eq!(order("second")["order_kind"], "purchase");
    assert_eq!(order("second")["fee_fen"], 28);

    let all = s.get("admin/books").await;
    assert_eq!(all["summary"]["income_fen"], 2568);
    assert_eq!(all["summary"]["profit_fen"], 2519);
    let groups = all["by_platform"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    let alipay = groups.iter().find(|v| v["platform"] == "alipay").unwrap();
    assert_eq!(alipay["profit_fen"], 2507);
    for (page, number) in [(1, "second"), (2, "first")] {
        let data = s
            .get(&format!(
                "admin/books?platform=alipay&kind=order&since=100&until=202&size=1&page={page}"
            ))
            .await;
        assert_eq!(data["total"], 2);
        assert_eq!(data["items"].as_array().unwrap().len(), 1);
        assert_eq!(data["items"][0]["out_trade_no"], number);
        assert_eq!(data["summary"]["profit_fen"], 2207);
        assert_eq!(data["summary"]["unverified_count"], 0);
    }
    assert_eq!(financial_state(&s).await, original);
}

#[tokio::test]
async fn only_admins_can_read_and_write_books_and_invalid_entries_are_rejected() {
    let s = TestSite::new().await;
    s.app.db.run(|c| {
        c.execute("INSERT INTO users(email,password_hash,group_id,aff_code,created_at)
            SELECT 'member@example.org',password_hash,group_id,'MEMBER',created_at FROM users WHERE id=1", [])?;
        Ok(())
    }).await.unwrap();
    let login = s
        .post(
            "login",
            json!({"email":"member@example.org","password":"only-test-pass"}),
        )
        .await;
    let token = login["token"].as_str().unwrap();
    let url = format!("{}/api/admin/books", s.root);
    assert_eq!(
        s.client.get(&url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let entry = json!({"platform":"shop","kind":"sale","method":"wechat",
        "amount_fen":50,"units":5,"idem_key":"sale"});
    let rate =
        json!({"platform":"shop","method":"wechat","bps":100,"fixed_fen":2,"idem_key":"rate"});
    let id = s.post(ENTRIES, entry.clone()).await["id"].as_i64().unwrap();
    for request in [
        s.client.get(&url),
        s.client.post(format!("{url}/entries")).json(&entry),
        s.client.post(format!("{url}/rates")).json(&rate),
        s.client
            .post(format!("{url}/entries/{id}/void"))
            .json(&json!({"reason":"误录"})),
    ] {
        assert_eq!(
            request.bearer_auth(token).send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    for (field, invalid) in [
        ("kind", json!("order")),
        ("amount_fen", json!(0.5)),
        ("units", json!(0)),
        ("fee_fen", json!(-1)),
        ("idem_key", json!("")),
    ] {
        let mut bad = entry.clone();
        bad["idem_key"] = json!("bad");
        bad[field] = invalid;
        reject(&s, ENTRIES, bad, StatusCode::BAD_REQUEST).await;
    }
    let mut bad = rate;
    bad["bps"] = json!(10001);
    reject(&s, RATES, bad, StatusCode::BAD_REQUEST).await;
    let report = s.get("admin/books").await;
    assert_eq!(report["total"], 1);
    assert_eq!(report["items"][0]["state"], "posted");
    assert_eq!(report["rates"], json!([]));
}
