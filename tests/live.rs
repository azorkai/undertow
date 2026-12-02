//! Live checks against public demo servers. They need the network and are ignored by default:
//!
//!   cargo test --test live -- --ignored --nocapture
//!
//! Audio goes into a software sink; no sound device is opened.

use undertow::model::AlbumList;

fn check(url: &str, user: &str, password: &str) {
    let (info, b) = undertow::probe::connect_for_probe(url, user, password)
        .unwrap_or_else(|e| panic!("cannot sign in to {url}: {e:#}"));
    println!("{}: {} {}", url, info.product, info.version);
    let albums = b.albums(&AlbumList::Newest, 0, 5).unwrap();
    assert!(!albums.is_empty(), "no albums at {url}");
    // Cover art: the URL must fetch and decode (nothing is kept or shown).
    let cover = albums
        .iter()
        .find_map(|a| a.cover.clone())
        .unwrap_or_else(|| panic!("no album at {url} has cover art"));
    let bytes = undertow::net::get_bytes(&b.cover_url(&cover, 128)).unwrap();
    let img = undertow::images::decode_cover(&bytes, 128).expect("cover decodes");
    println!("  cover {cover}: {}x{}", img.width(), img.height());
    let (album, tracks) = b.album(&albums[0].id).unwrap();
    println!(
        "  first album: {} - {} ({} tracks)",
        album.artist,
        album.name,
        tracks.len()
    );
    assert!(!tracks.is_empty());
    let r = undertow::probe::probe_server(url, user, password, 4.0).unwrap();
    println!("  {}", r.summary());
    assert!(r.seconds() >= 3.9, "only {:.2} s decoded", r.seconds());
    assert!(r.peak > 0.001, "the decoded audio is silent");
}

#[test]
#[ignore = "needs the network"]
fn navidrome_demo_streams_and_decodes() {
    check("https://demo.navidrome.org", "demo", "demo");
}

#[test]
#[ignore = "needs the network"]
fn jellyfin_demo_streams_and_decodes() {
    check("https://demo.jellyfin.org/stable", "demo", "");
}
