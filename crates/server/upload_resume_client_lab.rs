//! Isolated executable for actual HTTP tests of the desktop module (no GUI).
extern crate self as shared_core;
mod archive_upload;
pub mod integrity;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut file = tokio::fs::File::open(&args[3])
        .await
        .expect("fixture source");
    let (size, digest) = integrity::hash_open_file_and_rewind(&mut file)
        .await
        .expect("fixture digest");
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let mut events = Vec::new();
    let result = archive_upload::upload(
        &client,
        &args[1],
        &args[2],
        &mut file,
        &args[4],
        size,
        &digest,
        args.get(5).map(String::as_str),
        args.get(6).map(String::as_str),
        |event| events.push(event),
    )
    .await;
    let result = match result {
        Ok(result) => result,
        Err(archive_upload::UploadTransferError::Http(code)) => panic!("fixture HTTP {code}"),
        Err(_) => panic!("fixture upload failed"),
    };
    assert!(!events.is_empty());
    assert_eq!(events[0].acknowledged_bytes, result.resumed_bytes);
    assert_eq!(events.last().unwrap().acknowledged_bytes, size);
    assert_eq!(events.last().unwrap().phase, "complete");
    assert!(events.iter().all(|e| e.total_bytes == size && e.resumed_bytes == result.resumed_bytes && e.acknowledged_bytes <= size));
    assert!(events.windows(2).all(|pair| pair[0].acknowledged_bytes <= pair[1].acknowledged_bytes));
    if result.response.is_some() {
        assert_eq!(events[events.len()-2].phase, "verifying");
    }
    println!(
        "resumed_bytes={} status={}",
        result.resumed_bytes,
        result
            .response
            .map(|r| r.status().to_string())
            .unwrap_or_else(|| "already_committed".into())
    );
}
