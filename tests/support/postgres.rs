// Destructive fixtures are confined to randomly named databases in a
// disposable local PostgreSQL container. The server disappears with its tmpfs.
pub(crate) async fn test_database(url: &str) -> url::Url {
    let mut target = url::Url::parse(url).unwrap();
    assert!(target.query().is_none() && target.fragment().is_none());
    let config: tokio_postgres::Config = url.parse().unwrap();
    assert!(matches!(config.get_hosts(),[tokio_postgres::config::Host::Tcp(h)] if h=="127.0.0.1"));
    assert!(config.get_hostaddrs().is_empty());
    assert_eq!(config.get_dbname(), Some("postgres"));
    let (client, connection) = config.connect(tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(connection);
    let name = format!("test_{:032x}", rand::random::<u128>());
    client
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    target.set_path(&name);
    target
}
