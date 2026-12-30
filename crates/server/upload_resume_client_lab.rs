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
    let result = archive_upload::upload(
        &client, &args[1], &args[2], &mut file, &args[4], size, &digest, None,
    )
    .await;
    let result = match result {
        Ok(result) => result,
        Err(archive_upload::UploadTransferError::Http(code)) => panic!("fixture HTTP {code}"),
        Err(_) => panic!("fixture upload failed"),
    };
    println!(
        "resumed_bytes={} status={}",
        result.resumed_bytes,
        result
            .response
            .map(|r| r.status().to_string())
            .unwrap_or_else(|| "already_committed".into())
    );
}
