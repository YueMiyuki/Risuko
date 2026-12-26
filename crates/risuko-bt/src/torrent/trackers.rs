use super::*;

pub fn split_tracker_list(raw: &str) -> impl Iterator<Item = &str> {
    raw.split([',', '\n', '\r'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn split_tracker_lists<I, S>(raw: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    normalize_tracker_urls(raw, &[])
}

pub(crate) fn normalize_tracker_urls<I, S>(incoming: I, existing: &[String]) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen: HashSet<String> = existing.iter().cloned().collect();
    let mut out = Vec::new();
    for raw in incoming {
        for part in split_tracker_list(raw.as_ref()) {
            if seen.insert(part.to_string()) {
                out.push(part.to_string());
            }
        }
    }
    out
}

fn shuffle_tier(urls: &mut [String]) {
    let mut rng = rand::rng();
    for i in (1..urls.len()).rev() {
        let j = (rand::RngExt::random::<u64>(&mut rng) as usize) % (i + 1);
        urls.swap(i, j);
    }
}

pub(crate) fn declared_tracker_tiers(meta: &TorrentMeta) -> Vec<Vec<String>> {
    if meta.announce_list.iter().any(|tier| !tier.is_empty()) {
        meta.announce_list.clone()
    } else {
        meta.announce
            .as_deref()
            .map(|raw| {
                split_tracker_list(raw)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .into_iter()
            .collect()
    }
}

fn collect_tracker_tiers(meta: &TorrentMeta) -> Vec<Vec<String>> {
    let source = declared_tracker_tiers(meta);

    let mut seen = HashSet::new();
    source
        .into_iter()
        .map(|tier| {
            let mut urls = tier
                .into_iter()
                .filter(|url| seen.insert(url.clone()))
                .collect::<Vec<_>>();
            shuffle_tier(&mut urls);
            urls
        })
        .filter(|tier: &Vec<String>| !tier.is_empty())
        .collect()
}

pub(super) fn collect_announce_tiers(meta: &TorrentMeta) -> (Vec<Vec<String>>, usize) {
    let mut tiers = collect_obfuscated_tiers(meta);
    let obfuscated = tiers.len();
    let mut plain = collect_tracker_tiers(meta);
    for tier in &mut plain {
        tier.retain(|url| !tiers.iter().flatten().any(|known| known == url));
    }
    tiers.extend(plain.into_iter().filter(|tier| !tier.is_empty()));
    (tiers, obfuscated)
}

pub(super) fn flatten_tracker_tiers(tiers: &[Vec<String>]) -> Vec<String> {
    let mut seen = HashSet::new();
    tiers
        .iter()
        .flatten()
        .filter(|url| seen.insert(url.as_str()))
        .cloned()
        .collect()
}

pub(super) fn collect_obfuscated_tiers(meta: &TorrentMeta) -> Vec<Vec<String>> {
    let mut seen = HashSet::new();
    meta.obfuscate_announce_list
        .iter()
        .map(|tier| {
            let mut urls: Vec<String> = tier
                .iter()
                .filter(|url| url.starts_with("http://") || url.starts_with("https://"))
                .filter(|url| seen.insert((*url).clone()))
                .cloned()
                .collect();
            shuffle_tier(&mut urls);
            urls
        })
        .filter(|tier| !tier.is_empty())
        .collect()
}
