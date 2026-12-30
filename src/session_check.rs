use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use reqwest::{Client, StatusCode};
use steel_login::{GameProfile, SessionCheck};
use tokio::time::timeout;

const HAS_JOINED_URL: &str = "https://sessionserver.mojang.com/session/minecraft/hasJoined";
const SESSION_CHECK_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ATTEMPTS: u32 = 3;

type ProfileFuture = Pin<Box<dyn Future<Output = Option<GameProfile>> + Send>>;

pub fn session_check() -> SessionCheck {
    let client = Arc::new(OnceLock::new());
    Arc::new(move |username: String, server_hash: String| -> ProfileFuture {
        let client = Arc::clone(&client);
        Box::pin(async move {
            let client = client.get_or_init(build_client).as_ref()?;
            let url = format!("{HAS_JOINED_URL}?username={username}&serverId={server_hash}");
            timeout(SESSION_CHECK_TIMEOUT, has_joined(client, &url))
                .await
                .unwrap_or_else(|_| {
                    log::warn!("The session server did not answer in time");
                    None
                })
        })
    })
}

fn build_client() -> Option<Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    Client::builder()
        .build()
        .inspect_err(|error| log::error!("Failed to set up the session check: {error}"))
        .ok()
}

async fn has_joined(client: &Client, url: &str) -> Option<GameProfile> {
    for _ in 0..MAX_ATTEMPTS {
        match request_profile(client, url).await {
            Ok(profile) => return profile,
            Err(error) => {
                log::warn!("Session server request failed: {}", error.without_url());
            }
        }
    }
    None
}

async fn request_profile(client: &Client, url: &str) -> reqwest::Result<Option<GameProfile>> {
    let response = client.get(url).send().await?;
    if response.status() != StatusCode::OK {
        return Ok(None);
    }
    let body = response.bytes().await?;
    Ok(serde_json::from_slice(&body)
        .inspect_err(|error| log::warn!("Unreadable session server answer: {error}"))
        .ok())
}
