use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};

#[tokio::test]
async fn desk_scopes_filter_before_paging_and_check_detail_and_role() {
    let (site, support) = team_member_fixture().await;
    site.app.db.run(|c| {
        c.execute("INSERT INTO staff_access VALUES(2,'[\"support\"]','[]',1,1,1)", [])?;
        for id in 1..=24 {
            let kind = match id {
                20 => "refund",
                21 => "dispute",
                22 => "invoice",
                23 => "complaint",
                _ => "ticket",
            };
            let user = if id == 24 { 1 } else { 2 };
            c.execute("INSERT INTO service_cases(id,kind,user_id,creator,title,category,statement,expected,evidence,state,created_at,updated_at)
                VALUES(?1,?2,?3,?3,'Example','other','','','{}','open',1,1)", rusqlite::params![id,kind,user])?;
        }
        c.execute("INSERT INTO service_invoices(case_id,buyer,seller,unit,total,document)
            VALUES(22,'Buyer A','Mock','CNY',12.5,'INV-1')", [])?;
        Ok(())
    }).await.unwrap();
    let cases = "service/cases?staff=true&scope=tickets&q=Example";
    let first = site.get(cases).await;
    assert_eq!(first["total"], 21);
    assert_eq!(first["items"].as_array().unwrap().len(), 20);
    assert_eq!(first["items"][0]["kind"], "dispute");
    assert_eq!(first["items"][1]["kind"], "refund");
    assert!(first["items"][0].get("buyer").is_none());
    let rest = site.get(&format!("{cases}&offset=20")).await;
    assert_eq!(rest["total"], 21);
    assert_eq!(rest["items"].as_array().unwrap().len(), 1);
    assert_eq!(rest["items"][0]["id"], 1);
    let invoices = site
        .get("service/cases?staff=true&scope=invoices&q=buyer")
        .await;
    assert_eq!(invoices["total"], 1);
    let invoice = &invoices["items"][0];
    assert_eq!(invoice["id"], 22);
    assert_eq!(invoice["buyer"], "Buyer A");
    assert_eq!(invoice["invoice_total"], 12.5);
    assert_eq!(invoice["unit"], "CNY");
    assert_eq!(invoice["document"], "INV-1");
    let read = |path: &str, token: &str| {
        site.client
            .get(format!("{}/api/service/cases{path}", site.root))
            .bearer_auth(token)
            .send()
    };
    for path in [
        "/22?staff=true&scope=tickets",
        "/1?staff=true&scope=invoices",
        "?staff=true&scope=tickets&kind=invoice",
    ] {
        assert_eq!(read(path, &site.admin).await.unwrap().status(), 403);
    }
    let limited = value(read("?staff=true&scope=tickets", &support).await.unwrap()).await;
    assert_eq!(limited["kinds"], json!(["ticket"]));
    assert_eq!(limited["total"], 1);
    assert_eq!(limited["items"][0]["id"], 24);
    assert_eq!(
        read("?staff=true&scope=invoices", &support)
            .await
            .unwrap()
            .status(),
        403
    );
}

#[tokio::test]
async fn tickets_filter_by_title_status_and_unread_before_pagination() {
    let (site, token) = team_member_fixture().await;
    let url = |path: &str| format!("{}/api/service/cases{path}", site.root);
    let get = |path: &str| site.client.get(url(path)).bearer_auth(&token).send();
    let post = |path: &str, body: Value| {
        site.client
            .post(url(path))
            .bearer_auth(&token)
            .json(&body)
            .send()
    };
    for (i, category) in [
        "quota", "platform", "ui", "api", "refund", "account", "other",
    ]
    .iter()
    .enumerate()
    {
        let created = value(
            post(
                "",
                json!({"kind":"ticket","submission":format!("ticket-{i}"),
            "title":format!("Example {i}"),"category":category,"note":"example"}),
            )
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(created["id"], i + 1);
    }
    site.app.db.run(|c| {
        c.execute("INSERT INTO service_cases(kind,user_id,creator,title,category,statement,expected,evidence,state,created_at,updated_at)
            SELECT 'invoice',user_id,creator,'Example invoice','personal','','','{}','review',created_at,updated_at FROM service_cases WHERE id=1", [])?;
        Ok(())
    }).await.unwrap();
    let page = value(
        get("?exclude_invoice=1&title=EXAMPLE&status=processing&offset=6")
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(page["total"], 7);
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["id"], 1);
    assert_eq!(value(get("?kind=invoice").await.unwrap()).await["total"], 1);
    assert_eq!(value(get("?title=7").await.unwrap()).await["total"], 0);
    let ops = "ops/desk/cases/1/actions";
    site.post(ops, json!({"action":"claim","revision":1})).await;
    site.post(
        ops,
        json!({"action":"ask","note":"Please clarify","revision":2}),
    )
    .await;
    let pending = "?unread=1&status=reply&exclude_invoice=1";
    let unread = value(get(pending).await.unwrap()).await;
    assert_eq!(unread["total"], 1);
    assert_eq!(unread["items"][0]["status"], "reply");
    assert_eq!(value(get("/1").await.unwrap()).await["status"], "reply");
    site.post(ops, json!({"action":"note","note":"Private","revision":3}))
        .await;
    assert_eq!(value(get(pending).await.unwrap()).await["total"], 0);
    site.post(ops, json!({"action":"resolve","note":"Fixed","revision":4}))
        .await;
    for id in [1, 2] {
        value(
            post(&format!("/{id}/actions"), json!({"action":"close"}))
                .await
                .unwrap(),
        )
        .await;
    }
    assert_eq!(
        value(get("?status=done").await.unwrap()).await["items"][0]["id"],
        1
    );
    assert_eq!(
        value(get("?status=withdrawn").await.unwrap()).await["items"][0]["id"],
        2
    );
}

#[tokio::test]
async fn tickets_commit_images_as_one_message_and_validate_each_file() {
    let (site, token) = team_member_fixture().await;
    let url = |path: &str| format!("{}/api/service/cases{path}", site.root);
    let get = |path: &str| site.client.get(url(path)).bearer_auth(&token).send();
    let post = |path: &str, body: Value| {
        site.client
            .post(url(path))
            .bearer_auth(&token)
            .json(&body)
            .send()
    };
    let mut image = vec![0u8; 2 << 20];
    image[..12].copy_from_slice(b"RIFF\xf8\xff\x1f\x00WEBP");
    let file = json!({"name":"sample.webp","content":STANDARD.encode(&image)});
    let body = json!({"kind":"ticket","submission":"multi-001","category":"api","title":"Images",
        "note":"Look at these", "files":vec![file;5]});
    let created = value(post("", body).await.unwrap()).await;
    assert_eq!(created["id"], 1);
    let customer = value(get("/1").await.unwrap()).await;
    let staff = site.get("service/cases/1?staff=true").await;
    assert_eq!(customer["events"].as_array().unwrap().len(), 1);
    let files = &customer["events"][0]["files"];
    assert_eq!(files.as_array().unwrap().len(), 5);
    assert_eq!(staff["events"][0]["files"], *files);
    assert_eq!(staff["revision"], 1);
    let path = format!("/1/files/{}", files[4]["id"]);
    let bytes = get(&path).await.unwrap().bytes().await.unwrap();
    assert_eq!(bytes.as_ref(), image);
    let staff_file = format!("{}?staff=true", url(&path));
    assert_eq!(
        site.client
            .get(staff_file)
            .bearer_auth(&site.admin)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        bytes
    );
    assert_eq!(
        site.client
            .get(url(&path))
            .bearer_auth(&site.admin)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let png = json!({"name":"screen.png","content":STANDARD.encode(b"\x89PNG\r\n\x1a\n")});
    let reply = |images: Value| {
        post(
            "/1/actions",
            json!({"action":"reply","note":"More","files":images}),
        )
    };
    assert_eq!(
        reply(json!(vec![png.clone(); 6])).await.unwrap().status(),
        400
    );
    assert_eq!(
        reply(json!([png,{"name":"bad.png","content":"YWJj"}]))
            .await
            .unwrap()
            .status(),
        400
    );
    let detail = value(get("/1").await.unwrap()).await;
    assert_eq!(detail["files"].as_array().unwrap().len(), 5);
    assert_eq!(detail["events"].as_array().unwrap().len(), 1);
    value(reply(json!([png, png])).await.unwrap()).await;
    let detail = site.get("service/cases/1?staff=true").await;
    assert_eq!(detail["events"].as_array().unwrap().len(), 2);
    assert_eq!(detail["events"][1]["files"].as_array().unwrap().len(), 2);
    assert_eq!(detail["revision"], 2);
}
