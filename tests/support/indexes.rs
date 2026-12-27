use super::{App, config, test_database};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::{sleep, timeout},
};
use tokio_postgres::{Client, NoTls};

fn program(path: &Path, url: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bit-api"));
    cmd.env_clear().current_dir(path).kill_on_drop(true);
    for key in ["SYSTEMROOT", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("BITAPI_DB_DRIVER", "postgres")
        .env("BITAPI_POSTGRES_URL", url)
        .env("BITAPI_DB", config(path).path)
        .env("BITAPI_ADMIN_KEY", config(path).admin_key)
        .env("BITAPI_REQUIRE_EXISTING_DB", "1")
        .env("BITAPI_HOST", "127.0.0.1")
        .env("BITAPI_PORT", "0")
        .env("BITAPI_PRICING_URL", "")
        .env("BITAPI_ALERT_WEBHOOK_URL", "");
    cmd
}

async fn connect(url: &str) -> Client {
    let (client, driver) = tokio_postgres::connect(url, NoTls).await.unwrap();
    tokio::spawn(driver);
    client
        .batch_execute("SET search_path=bitapi; SET lock_timeout='1s'")
        .await
        .unwrap();
    client
}

async fn wait_for(client: &Client, sql: &str) {
    timeout(Duration::from_secs(10), async {
        while !client.query_one(sql, &[]).await.unwrap().get::<_, bool>(0) {
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out: {sql}"));
}

#[tokio::test]
#[ignore = "requires BITAPI_PG_TEST_URL on a disposable PostgreSQL 16+ server"]
async fn postgres_online_indexes_allow_startup_and_writes_and_repair_interrupted_builds() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let target = test_database(&std::env::var("BITAPI_PG_TEST_URL").unwrap()).await;
    let url = target.as_str();
    let prepare = || async {
        timeout(
            Duration::from_secs(10),
            program(path, url)
                .arg("--prepare-postgres-indexes")
                .output(),
        )
        .await
        .unwrap()
        .unwrap()
    };
    // Preparing an unknown database must not initialize a site.
    assert!(!prepare().await.status.success());
    let db = connect(url).await;
    assert!(
        !db.query_one("SELECT to_regnamespace('bitapi') IS NOT NULL", &[])
            .await
            .unwrap()
            .get::<_, bool>(0)
    );
    drop(App::open_postgres(config(path), url).unwrap());
    let defs = || async {
        db.query(
            "SELECT c.relname,pg_get_indexdef(i.indexrelid) FROM pg_index i
            JOIN pg_class c ON c.oid=i.indexrelid WHERE c.relnamespace='bitapi'::regnamespace
            AND i.indisvalid AND i.indisready ORDER BY c.relname",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.get::<_, String>(0), r.get::<_, String>(1)))
        .collect::<Vec<_>>()
    };
    let original = defs().await;
    db.batch_execute("INSERT INTO usage_logs(user_id,model,created_at,actual_cost) VALUES(1,'before',100,0.5);
        DROP INDEX ix_usage_injected_spend,ix_usage_unassigned_time,ix_annread_version,ix_gpt_parent").await.unwrap();
    let writer = connect(url).await;
    writer
        .batch_execute("BEGIN; LOCK TABLE usage_logs IN ROW EXCLUSIVE MODE")
        .await
        .unwrap();
    let mut app = program(path, url).stdout(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(app.stdout.take().unwrap()).lines();
    let addr = timeout(Duration::from_secs(8), async {
        loop {
            let line = lines
                .next_line()
                .await
                .unwrap()
                .expect("gateway failed to start");
            if let Some(addr) = line.strip_prefix("[bitapi] Rust listening on ") {
                break addr.to_owned();
            }
        }
    })
    .await
    .unwrap();
    wait_for(
        &db,
        "SELECT EXISTS(SELECT FROM pg_stat_progress_create_index
        WHERE relid='bitapi.usage_logs'::regclass AND command='CREATE INDEX CONCURRENTLY')",
    )
    .await;
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let health = http
        .get(format!("http://{addr}/health"))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(health["ok"], true);
    let credentials = config(path);
    let login = http
        .post(format!("http://{addr}/api/login"))
        .json(&serde_json::json!({"email":credentials.email,"password":credentials.password}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(login["role"], "admin");
    // Both the table and the application's exclusive writer lock must be free.
    db.batch_execute(
        "BEGIN; SELECT pg_advisory_xact_lock(186699102,1);
        INSERT INTO usage_logs(user_id,model,created_at,actual_cost) VALUES(1,'during',101,0.25);
        COMMIT",
    )
    .await
    .unwrap();
    let duplicate = prepare().await;
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("已有建索引任务"));
    writer.batch_execute("COMMIT").await.unwrap();
    wait_for(&db,"SELECT count(*)=2 FROM pg_index WHERE indexrelid IN
        (to_regclass('ix_usage_injected_spend'),to_regclass('ix_usage_unassigned_time')) AND indisvalid AND indisready").await;
    app.kill().await.unwrap();
    assert_eq!(defs().await, original);

    // A cancelled concurrent build can leave a named, unusable index.
    db.batch_execute("DROP INDEX ix_usage_user_page")
        .await
        .unwrap();
    writer
        .batch_execute("BEGIN; LOCK TABLE usage_logs IN ROW EXCLUSIVE MODE")
        .await
        .unwrap();
    let err = db
        .batch_execute("CREATE INDEX CONCURRENTLY ix_usage_user_page ON usage_logs(user_id,id)")
        .await
        .unwrap_err();
    assert_eq!(err.code().unwrap().code(), "55P03");
    writer.batch_execute("COMMIT").await.unwrap();
    wait_for(&db,"SELECT EXISTS(SELECT FROM pg_index WHERE indexrelid=to_regclass('ix_usage_user_page') AND NOT indisvalid)").await;
    for _ in 0..2 {
        let output = prepare().await;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(defs().await, original);
    }
    // The previous release lacked the inventory revision table and its
    // triggers as well as both expression indexes. Only the latter may be
    // prepared while the old release is still accepting writes.
    db.batch_execute(
        "DROP FUNCTION monitor_inventory_changed() CASCADE;
         DROP TABLE monitor_inventory;
         DROP INDEX ix_usage_injected_spend,ix_usage_unassigned_time,ix_probe_schedule",
    )
    .await
    .unwrap();
    let output = prepare().await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        db.query_one("SELECT to_regclass('monitor_inventory') IS NULL", &[])
            .await
            .unwrap()
            .get::<_, bool>(0)
    );
    let indexes = "SELECT array_agg(indexrelid::bigint ORDER BY indexrelid) FROM pg_index
        WHERE indrelid='usage_logs'::regclass";
    let before: Vec<i64> = db.query_one(indexes, &[]).await.unwrap().get(0);
    drop(App::open_postgres(config(path), url).unwrap());
    assert_eq!(
        db.query_one(indexes, &[])
            .await
            .unwrap()
            .get::<_, Vec<i64>>(0),
        before
    );
    assert!(
        db.query_one(
            "SELECT EXISTS(SELECT FROM pg_trigger WHERE tgrelid='usage_logs'::regclass
        AND tgname='monitor_cost_credit')",
            &[]
        )
        .await
        .unwrap()
        .get::<_, bool>(0)
    );
    assert_eq!(defs().await, original);
    let counts = db.query_one("SELECT count(*),sum(actual_cost),(SELECT sum(requests)::bigint FROM usage_totals) FROM usage_logs",&[]).await.unwrap();
    assert_eq!(counts.get::<_, i64>(0), 2);
    assert_eq!(counts.get::<_, f64>(1), 0.75);
    assert_eq!(counts.get::<_, i64>(2), 2);
}
