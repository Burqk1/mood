//! Spotify playback smoke test.
//!
//! 1. First run: opens Spotify's own login page in the browser (OAuth PKCE,
//!    redirect to http://127.0.0.1:5588/login). We never see the password.
//!    The reusable credentials Spotify returns are cached in
//!    %APPDATA%\muzik-test\ so later runs log in without the browser.
//! 2. Connects a librespot session, prints the account type (premium?),
//!    then streams one track at 320 kbps to the default audio device.
//!
//! No audio is written to disk (no audio cache, no offline files).
//!
//! Usage: spot-test [TRACK_ID_OR_URI] [seconds]

use librespot::core::{
    authentication::Credentials, cache::Cache, config::SessionConfig, session::Session,
    spotify_id::SpotifyId, SpotifyUri,
};
use librespot::oauth::OAuthClientBuilder;
use librespot::playback::{
    audio_backend,
    config::{AudioFormat, Bitrate, PlayerConfig},
    mixer::NoOpVolume,
    player::{Player, PlayerEvent},
};
use std::time::{Duration, Instant};

/// Scopes the librespot binary asks for (subset that playback needs).
const SCOPES: &[&str] = &[
    "streaming",
    "user-read-private",
    "user-read-email",
    "user-library-read",
    "playlist-read-private",
    "user-read-playback-state",
    "user-modify-playback-state",
];

fn track_id(arg: &str) -> Result<SpotifyId, String> {
    // accept base62, spotify:track:ID or https://open.spotify.com/track/ID?...
    let id = arg
        .rsplit(|c| c == ':' || c == '/')
        .next()
        .unwrap_or(arg)
        .split('?')
        .next()
        .unwrap_or(arg);
    SpotifyId::from_base62(id).map_err(|e| format!("gecersiz sarki kimligi {arg}: {e}"))
}

#[tokio::main]
async fn main() {
    env_logger::Builder::new().parse_filters("librespot=info,spot_test=info").init();
    let args: Vec<String> = std::env::args().collect();
    // default: a widely known public track, only used to prove playback works
    let track = args.get(1).map(String::as_str).unwrap_or("4cOdK2wGLETKBW3PvgPWqT");
    let secs: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(25);

    let dir = std::path::PathBuf::from(std::env::var("APPDATA").expect("APPDATA")).join("muzik-test");
    // credentials only; audio_path None = nothing from the stream is stored
    let cache = Cache::new(Some(&dir), None, None, None).expect("cache");

    let session_config = SessionConfig::default();
    let credentials = match cache.credentials() {
        Some(c) => {
            println!("Kayitli oturum bulundu, tarayici acilmadan baglaniliyor.");
            c
        }
        None => {
            println!("Tarayicida Spotify giris sayfasi aciliyor. Giris yapip izin verin...");
            let client = OAuthClientBuilder::new(&session_config.client_id, "http://127.0.0.1:5588/login", SCOPES.to_vec())
                .open_in_browser()
                .with_custom_message("Giris tamam. Bu sekmeyi kapatip programa donebilirsiniz.")
                .build()
                .expect("oauth client");
            let token = match client.get_access_token() {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("HATA: Spotify girisi basarisiz: {e}");
                    std::process::exit(1);
                }
            };
            Credentials::with_access_token(token.access_token)
        }
    };

    let session = Session::new(session_config, Some(cache));
    let t = Instant::now();
    if let Err(e) = session.connect(credentials, true).await {
        eprintln!("HATA: oturum acilamadi: {e}");
        std::process::exit(1);
    }
    println!(
        "Baglandi ({} ms). Hesap: {}  tur: {}  ulke: {}",
        t.elapsed().as_millis(),
        session.username(),
        session.get_user_attribute("type").unwrap_or_else(|| "?".into()),
        session.country()
    );

    let id = match track_id(track) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("HATA: {e}");
            std::process::exit(1);
        }
    };
    let player_config = PlayerConfig { bitrate: Bitrate::Bitrate320, ..PlayerConfig::default() };
    let backend = audio_backend::find(None).expect("ses arka ucu");
    let player = Player::new(player_config, session.clone(), Box::new(NoOpVolume), move || {
        backend(None, AudioFormat::default())
    });
    let mut events = player.get_player_event_channel();

    let t = Instant::now();
    player.load(SpotifyUri::Track { id }, true, 0);
    println!("Yukleniyor: {}", id.to_base62().unwrap_or_default());

    let deadline = tokio::time::sleep(Duration::from_secs(secs + 15));
    tokio::pin!(deadline);
    let mut started: Option<Instant> = None;
    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Some(PlayerEvent::Playing { position_ms, .. }) => {
                    if started.is_none() {
                        println!("CALIYOR: ilk ses {} ms sonra (konum {} ms). {} sn dinletilecek.", t.elapsed().as_millis(), position_ms, secs);
                        started = Some(Instant::now());
                    }
                }
                Some(PlayerEvent::TrackChanged { audio_item }) => {
                    println!("Sarki: {} ({} ms)", audio_item.name, audio_item.duration_ms);
                }
                Some(PlayerEvent::Unavailable { .. }) => {
                    eprintln!("HATA: sarki calinamiyor (Unavailable)");
                    break;
                }
                Some(PlayerEvent::EndOfTrack { .. }) | Some(PlayerEvent::Stopped { .. }) => {
                    println!("Sarki bitti.");
                    break;
                }
                Some(_) => {}
                None => break,
            },
            _ = tokio::time::sleep(Duration::from_millis(200)) => {
                if started.is_some_and(|s| s.elapsed() >= Duration::from_secs(secs)) {
                    println!("Test tamam: {} sn sorunsuz caldi.", secs);
                    break;
                }
            }
            _ = &mut deadline => {
                eprintln!("HATA: zaman asimi, ses baslamadi.");
                break;
            }
        }
    }
    player.stop();
    tokio::time::sleep(Duration::from_millis(300)).await;
}
