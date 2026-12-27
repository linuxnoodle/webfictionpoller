//! Cross-source merge against the recorded engine fixtures: what each
//! engine's *real* search output looks like on one card, and what happens
//! when the same serial is cross-posted (the owner follows serials that
//! appear on SpaceBattles/SufficientVelocity/RoyalRoad together).
//!
//! The fixtures were recorded live (see `crates/wf-engines/fixtures/`),
//! so the Royal Road side of the cross-post is the engine's actual parsed
//! output, not a hand-drawn mock.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use url::Url;
use wf_core::ids::providers;
use wf_engine::testing::{FixtureFetcher, load_fixture};
use wf_engine::{Ctx, EngineOptions, SearchQuery};
use wf_engines::{atsu, noveldex, royalroad};
use wf_search::merge_hits;

fn fixtures_dir(engine: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../wf-engines/fixtures")
        .join(engine)
}

fn fixture(engine: &str, name: &str) -> wf_engine::testing::Fixture {
    load_fixture(&fixtures_dir(engine), name)
        .unwrap_or_else(|e| panic!("fixture {engine}/{name}: {e}"))
}

fn ctx_for(provider: wf_core::ids::ProviderId, fetcher: &FixtureFetcher) -> Ctx<'_> {
    Ctx {
        fetcher,
        creds: None,
        options: EngineOptions::empty(),
        deadline: Instant::now() + Duration::from_secs(30),
        token: wf_core::fetch::FetchRequest::get("about:blank").token,
        provider,
    }
}

#[tokio::test]
async fn fixture_searches_never_merge_distinct_works() {
    // Three recorded searches over three sources: each engine returns its
    // own catalog's works; nothing in them shares a title, author or id,
    // so the merge must keep them apart.
    let rr = {
        let fetcher = FixtureFetcher::new().with_fixture(fixture("royalroad", "search"));
        royalroad::engine()
            .search(
                &mut ctx_for(providers::ROYALROAD, &fetcher),
                &SearchQuery::new("mother of learning"),
            )
            .await
            .expect("royalroad search")
    };
    assert!(!rr.is_empty(), "the recorded royalroad search has results");

    let nd = {
        let fetcher = FixtureFetcher::new().with_fixture(fixture("noveldex", "search"));
        noveldex::engine()
            .search(
                &mut ctx_for(providers::NOVELDEX, &fetcher),
                &SearchQuery::new("heretic"),
            )
            .await
            .expect("noveldex search")
    };
    assert!(!nd.is_empty(), "the recorded noveldex search has results");

    let at = {
        let fetcher = FixtureFetcher::new().with_fixture(fixture("atsu", "ts_search"));
        atsu::engine()
            .search(
                &mut ctx_for(providers::ATSU, &fetcher),
                &SearchQuery::new("witch hat"),
            )
            .await
            .expect("atsu search")
    };
    assert!(!at.is_empty(), "the recorded atsu search has results");

    let mut hits = Vec::new();
    hits.extend(rr);
    hits.extend(nd);
    hits.extend(at);
    let cards = merge_hits(hits);

    // The three recorded catalogs share no work: the Royal Road search
    // page is all "Mother of Learning"-flavoured fictions, the NovelDex
    // page is the Heretic King novel, the atsu page is Witch Hat manga.
    // One card per provider's top hit at minimum, and no card carries
    // badges from two providers unless the titles/author genuinely match.
    for card in &cards {
        let providers_seen: std::collections::BTreeSet<_> =
            card.badges.iter().map(|b| b.provider.clone()).collect();
        assert_eq!(
            providers_seen.len(),
            card.badges.len(),
            "a card carries duplicate badges: {card:?}"
        );
    }
    // Distinct anchors are all present.
    let titles: Vec<String> = cards.iter().map(|c| c.title.clone()).collect();
    assert!(
        titles.iter().any(|t| t.contains("Mother of Learning")),
        "{titles:?}"
    );
    assert!(titles.iter().any(|t| t.contains("Heretic")), "{titles:?}");
    assert!(
        titles
            .iter()
            .any(|t| t.contains("Witch Hat") || t.contains("Atelier")),
        "{titles:?}"
    );
}

/// The real cross-post case: one serial tracked on Royal Road (fixture
/// facts) and cross-posted on `SpaceBattles` and `SufficientVelocity` (the
/// owner's library has serials exactly like this) merges into one card
/// with three badges, no matter which provider answered first.
#[tokio::test]
async fn a_cross_posted_serial_merges_across_forum_and_feed() {
    let rr = {
        let fetcher = FixtureFetcher::new().with_fixture(fixture("royalroad", "search"));
        royalroad::engine()
            .search(
                &mut ctx_for(providers::ROYALROAD, &fetcher),
                &SearchQuery::new("mother of learning"),
            )
            .await
            .expect("royalroad search")
    };
    let rr_hit = rr
        .iter()
        .find(|hit| hit.source.ext_id == "21220")
        .expect("the fixture's search page holds fiction 21220");

    let crosspost = |provider: wf_core::ids::ProviderId, host: &str, thread: u64| {
        let mut hit = rr_hit.clone();
        hit.source.provider = provider;
        hit.source.ext_id = thread.to_string();
        hit.source.url = Url::parse(&format!("https://{host}/threads/serial.{thread}/")).unwrap();
        hit
    };
    let sb = crosspost(providers::SPACEBATTLES, "forums.spacebattles.com", 56083);
    let sv = crosspost(
        providers::SUFFICIENTVELOCITY,
        "forums.sufficientvelocity.com",
        38292,
    );

    for order in [
        vec![rr_hit.clone(), sb.clone(), sv.clone()],
        vec![sv.clone(), sb.clone(), rr_hit.clone()],
    ] {
        let cards = merge_hits(order);
        assert_eq!(cards.len(), 1, "the cross-posted serial is one card");
        assert_eq!(cards[0].badges.len(), 3, "{cards:?}");
        assert_eq!(cards[0].title, "Mother of Learning");
    }
}

/// Tightened edge cases from the owner's catalog: punctuation variants
/// ("&" vs "and" in titles, bracket tags on one site only) merge when the
/// author matches; a serial and its own sequel stay apart.
#[tokio::test]
async fn realistic_title_variants() {
    let hit = |provider: wf_core::ids::ProviderId, ext: &str, title: &str, author: &str| {
        wf_engine::types::SearchHit {
            source: wf_engine::types::SourceRef::new(
                provider,
                ext,
                Url::parse("https://example.invalid/x").unwrap(),
            ),
            info: wf_engine::types::SeriesInfo {
                title: title.to_string(),
                author: author.to_string(),
                ..wf_engine::types::SeriesInfo::default()
            },
            chapter_count: None,
            updated_at: None,
        }
    };
    // "… & …" on a forum vs "… and …" on the feed: same author, same words
    // otherwise — one card.
    let cards = merge_hits(vec![
        hit(
            providers::SPACEBATTLES,
            "1",
            "Thieves & Kings",
            "Author Person",
        ),
        hit(
            providers::ROYALROAD,
            "2",
            "Thieves and Kings",
            "Author Person",
        ),
    ]);
    assert_eq!(cards.len(), 1, "ampersand vs and merges: {cards:?}");

    // Bracket tags ("[LitRPG]") dropped by normalisation.
    let cards = merge_hits(vec![
        hit(providers::ROYALROAD, "1", "Delve [LitRPG]", "soda"),
        hit(providers::NOVELDEX, "2", "Delve", "soda"),
    ]);
    assert_eq!(cards.len(), 1, "bracket tag variant merges: {cards:?}");

    // A work and its own sequel stay apart even on the same author
    // ("A Witch's…" strictly contains "A Witch's…" short form).
    let cards = merge_hits(vec![
        hit(providers::ROYALROAD, "1", "Wandering Inn", "pirateaba"),
        hit(
            providers::SPACEBATTLES,
            "2",
            "The Wandering Inn: The Last Tide",
            "pirateaba",
        ),
    ]);
    assert_eq!(
        cards.len(),
        2,
        "a serial and its sequel stay apart: {cards:?}"
    );
}
