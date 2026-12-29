#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Identifier {
    Number(u64),
    Word(String),
}

// The order of the variants is the order of versions
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Prerelease(Vec<Identifier>),
    Release,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    numbers: [u64; 3],
    stage: Stage,
}

fn parse(text: &str) -> Option<Version> {
    let text = text.trim().trim_start_matches(['v', 'V']);
    let text = text.split('+').next()?;
    let (numbers, stage) = match text.split_once('-') {
        Some((_, "")) => return None,
        Some((numbers, pre)) => {
            let identifier = |part: &str| {
                let number = part.parse().map(Identifier::Number);
                number.unwrap_or_else(|_| Identifier::Word(part.to_string()))
            };
            let identifiers = pre.split('.').map(identifier).collect();
            (numbers, Stage::Prerelease(identifiers))
        }
        None => (text, Stage::Release),
    };
    let numbers: Vec<u64> = numbers
        .split('.')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let numbers = numbers.try_into().ok()?;
    Some(Version { numbers, stage })
}

pub fn is_newer(current: &str, candidate: &str) -> bool {
    match (parse(current), parse(candidate)) {
        (Some(current), Some(candidate)) => candidate > current,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::is_newer;

    #[test]
    fn only_a_newer_version_is_offered() {
        assert!(!is_newer("1.3.0", "1.3.0"));
        assert!(!is_newer("1.3.0", "1.2.9"));
        assert!(!is_newer("1.3.0", "1.3.0-rc.1"));
        assert!(is_newer("1.3.0-rc.1", "1.3.0"));
        assert!(is_newer("1.3.0-rc.2", "1.3.0-rc.10"));
        assert!(is_newer("1.3.0-rc", "1.3.0-rc.1"));
        assert!(is_newer("1.3.0", "v1.4.0"));
        assert!(!is_newer("1.3.0", ""));
        assert!(!is_newer("1.3.0", "1.4"));
    }
}
