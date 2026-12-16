use crate::{
    report::{LinkEconomy, PartsSupplier, PlatformCount, ResharedLink},
    stats::Tally,
};
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};

/// One link posted in a message, as Wrapped reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkRow {
    pub sender_id: i64,
    pub message_id: i64,
    pub platform: String,
    /// Equal for links to the same thing.
    pub key: String,
    pub url: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Default)]
pub(super) struct LinkTally {
    links: u32,
    platforms: HashMap<String, u32>,
    reposts: u32,
}

impl LinkTally {
    fn add(&mut self, link: &LinkRow, repost: bool) {
        if repost {
            self.reposts = self.reposts.saturating_add(1);
        } else {
            self.links = self.links.saturating_add(1);
            if let Some(count) = self.platforms.get_mut(&link.platform) {
                *count = count.saturating_add(1);
            } else {
                self.platforms.insert(link.platform.clone(), 1);
            }
        }
    }

    pub(super) fn parts_supplier(&self) -> PartsSupplier {
        let mut platforms: Vec<PlatformCount> = self
            .platforms
            .iter()
            .map(|(platform, &links)| PlatformCount {
                platform: platform.clone(),
                links,
            })
            .collect();
        platforms.sort_by(|left, right| {
            right
                .links
                .cmp(&left.links)
                .then_with(|| left.platform.cmp(&right.platform))
        });
        PartsSupplier {
            links: self.links,
            platforms,
            reposts: self.reposts,
        }
    }
}

impl Tally<'_> {
    pub(super) fn link_tallies(&self) -> (HashMap<i64, LinkTally>, LinkEconomy) {
        let mut links: Vec<&LinkRow> = self.links.iter().collect();
        links.sort_by_key(|link| (link.created_at, link.message_id));
        let mut seen: HashSet<&str> =
            HashSet::with_capacity(self.prior_links.len().saturating_add(links.len()));
        seen.extend(self.prior_links.iter().map(String::as_str));
        let mut people: HashMap<i64, LinkTally> = HashMap::new();
        let mut group = LinkTally::default();
        let mut shares: HashMap<&str, (u32, &LinkRow)> = HashMap::new();
        for link in links {
            let repost = !seen.insert(link.key.as_str());
            if !self.season.contains(link.created_at) {
                continue;
            }
            group.add(link, repost);
            people.entry(link.sender_id).or_default().add(link, repost);
            let (count, latest) = shares.entry(&link.key).or_insert((0, link));
            *count = count.saturating_add(1);
            *latest = link;
        }
        let most_reshared = shares
            .values()
            .filter(|(shares, _)| *shares > 1)
            .max_by_key(|(shares, latest)| (*shares, latest.created_at))
            .map(|(shares, latest)| ResharedLink {
                url: latest.url.clone(),
                shares: *shares,
            });
        let supplier = group.parts_supplier();
        (
            people,
            LinkEconomy {
                links: supplier.links,
                platforms: supplier.platforms,
                reposts: supplier.reposts,
                most_reshared,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        stats::test_helpers::{ALICE, BOB, CARL, compute, regulars, stats},
        test_support::utc,
    };

    fn link(sender_id: i64, at: &str, platform: &str, key: &str) -> LinkRow {
        LinkRow {
            sender_id,
            message_id: 0,
            platform: platform.to_owned(),
            key: key.to_owned(),
            url: format!("https://example.com/{key}?at={at}"),
            created_at: utc(at),
        }
    }

    #[test]
    fn the_first_sender_of_a_link_gets_it_and_later_posts_are_reposts() {
        let links = vec![
            link(BOB, "2025-12-01T10:00:00Z", "Instagram", "reel-1"),
            link(ALICE, "2026-02-01T10:00:00Z", "Instagram", "reel-1"),
            link(ALICE, "2026-02-01T11:00:00Z", "TikTok", "clip-1"),
            link(ALICE, "2026-02-01T12:00:00Z", "Instagram", "reel-2"),
            link(ALICE, "2026-02-01T12:30:00Z", "YouTube", "video-1"),
            link(BOB, "2026-02-02T10:00:00Z", "TikTok", "clip-1"),
            link(CARL, "2026-02-03T10:00:00Z", "TikTok", "clip-1"),
            link(ALICE, "2026-02-04T10:00:00Z", "Instagram", "reel-2"),
            link(ALICE, "2026-03-21T12:00:00Z", "Instagram", "reel-3"),
        ];
        let report = compute(regulars(), links, &[]);

        let supplier = &stats(&report, ALICE).parts_supplier;
        assert_eq!(supplier.links, 3);
        // Her post of Bob's pre-season reel-1 and her second reel-2.
        assert_eq!(supplier.reposts, 2);
        let platforms: Vec<(&str, u32)> = supplier
            .platforms
            .iter()
            .map(|platform| (platform.platform.as_str(), platform.links))
            .collect();
        assert_eq!(platforms, [("Instagram", 1), ("TikTok", 1), ("YouTube", 1)]);
        let bob = &stats(&report, BOB).parts_supplier;
        assert_eq!((bob.links, bob.reposts), (0, 1));

        let economy = &report.group.links;
        assert_eq!((economy.links, economy.reposts), (3, 4));
        assert_eq!(
            economy.most_reshared,
            Some(ResharedLink {
                url: "https://example.com/clip-1?at=2026-02-03T10:00:00Z".to_owned(),
                shares: 3,
            })
        );
    }
}
