use std::time::Duration;

use dst_server::{
    ErrorCode, Outcome, Result, SteamClient,
    steam::{AppId, PublishedFile, PublishedFileId, QueryOptions, ResultCode, SteamConfig},
};

#[tokio::test]
async fn invalid_queries_return_sdk_errors_before_dispatch() -> Result<()> {
    let client = SteamClient::new_with(SteamConfig {
        endpoint: "http://127.0.0.1:1/".into(),
        ..SteamConfig::default()
    })?;
    let empty: Result<Vec<PublishedFile>> = client.get_published_file_details(&[]).await;
    assert_eq!(empty.unwrap_err().code, ErrorCode::Invalid);
    let zero: Result<Vec<PublishedFile>> = client
        .get_published_file_details_with(
            &[PublishedFileId(1)],
            QueryOptions {
                request_timeout: Some(Duration::ZERO),
                ..QueryOptions::default()
            },
        )
        .await;
    assert_eq!(zero.unwrap_err().details()["field"], "request_timeout");
    Ok(())
}

#[tokio::test]
#[ignore = "queries the public Steam API; run explicitly with --ignored --nocapture"]
async fn anonymous_dst_workshop_queries() -> Result<()> {
    let proxy = std::env::var("DST_SERVER_MOD_PROXY")
        .ok()
        .filter(|proxy| !proxy.is_empty());
    let client = SteamClient::new_with(SteamConfig {
        proxy,
        ..SteamConfig::default()
    })?;
    let ids = [2189004162, 1803285852, 378160973, 347079953, 1840284484].map(PublishedFileId);
    let files = client.get_published_file_details(&ids).await?;
    assert_eq!(files.len(), ids.len());
    for (file, id) in files.into_iter().zip(ids) {
        assert_eq!(file.id, id);
        let details = match file.result {
            Outcome::Success { value } => value,
            Outcome::Failure { error } => return Err(error),
        };
        assert_eq!(details.consumer_app_id, AppId(322330));
        assert!(details.file_size > 0);
        assert!(details.content_handle.0 != 0 && details.content_handle.0 != u64::MAX);
        assert!(details.updated_at >= details.created_at);
        println!(
            "{}: app={} content={} bytes={} updated={}",
            id,
            details.consumer_app_id.0,
            details.content_handle.0,
            details.file_size,
            details.updated_at
        );
    }
    let mixed = client
        .get_published_file_details(&[ids[0], PublishedFileId(u64::MAX)])
        .await?;
    assert!(matches!(mixed[0].result, Outcome::Success { .. }));
    assert_eq!(mixed[1].result_code, Some(ResultCode::FILE_NOT_FOUND));
    assert!(matches!(mixed[1].result, Outcome::Failure { .. }));
    let repeated = client.get_published_file_details(&[ids[1], ids[1]]).await?;
    assert_eq!(repeated.len(), 2);
    assert!(
        repeated
            .iter()
            .all(|file| file.id == ids[1] && matches!(file.result, Outcome::Success { .. }))
    );
    let single = client.get_published_file_details(&ids[..1]).await?;
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].id, ids[0]);
    assert!(matches!(single[0].result, Outcome::Success { .. }));
    Ok(())
}
