use data_encoding::BASE32_NOPAD;
use tiger::{Digest, Tiger};

pub const HASH_LEN: usize = 24;
const LEAF_BYTES: usize = 1024;

pub fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            ' ' => out.push_str("\\s"),
            '\n' => out.push_str("\\n"),
            '\\' => out.push_str("\\\\"),
            other => out.push(other),
        }
    }
    out
}

pub fn unescape(value: &str) -> Option<String> {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            's' => out.push(' '),
            'n' => out.push('\n'),
            '\\' => out.push('\\'),
            _ => return None,
        }
    }
    Some(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub kind: char,
    pub command: String,
    pub from: Option<String>,
    pub to: Option<String>,
    pub params: Vec<String>,
}

impl Message {
    pub fn parse(line: &str) -> Option<Self> {
        let line = line.trim_end_matches(['\r', '\n']);
        let mut tokens = line.split(' ');
        let fourcc = tokens.next()?;
        if fourcc.len() != 4 || !fourcc.is_ascii() {
            return None;
        }
        let kind = fourcc.chars().next()?;
        let command = fourcc[1..].to_string();
        let (mut from, mut to) = (None, None);
        match kind {
            'B' | 'F' | 'U' => from = Some(tokens.next()?.to_string()),
            'D' | 'E' => {
                from = Some(tokens.next()?.to_string());
                to = Some(tokens.next()?.to_string());
            }
            'C' | 'I' | 'H' => {}
            _ => return None,
        }
        let mut params = Vec::new();
        for token in tokens {
            if token.is_empty() || (kind == 'F' && token.starts_with(['+', '-'])) {
                continue;
            }
            params.push(unescape(token)?);
        }
        Some(Self {
            kind,
            command,
            from,
            to,
            params,
        })
    }

    pub fn is(&self, command: &str) -> bool {
        self.command == command
    }

    pub fn named(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find_map(|param| param.strip_prefix(name))
    }

    pub fn named_after(&self, positional: usize, name: &str) -> Option<&str> {
        self.params
            .iter()
            .skip(positional)
            .find_map(|param| param.strip_prefix(name))
    }
}

pub fn line(fourcc: &str, header: &[&str], params: &[String]) -> String {
    let mut out = String::from(fourcc);
    for part in header {
        out.push(' ');
        out.push_str(part);
    }
    for param in params {
        out.push(' ');
        out.push_str(&escape(param));
    }
    out.push('\n');
    out
}

pub fn base32(bytes: &[u8]) -> String {
    BASE32_NOPAD.encode(bytes)
}

pub fn base32_hash(text: &str) -> Option<[u8; HASH_LEN]> {
    let bytes = BASE32_NOPAD
        .decode(text.to_ascii_uppercase().as_bytes())
        .ok()?;
    bytes.try_into().ok()
}

pub fn tiger(data: &[u8]) -> [u8; HASH_LEN] {
    Tiger::digest(data).into()
}

pub fn password_reply(password: &str, challenge: &[u8]) -> String {
    let mut hasher = Tiger::new();
    hasher.update(password.as_bytes());
    hasher.update(challenge);
    let hash: [u8; HASH_LEN] = hasher.finalize().into();
    base32(&hash)
}

pub struct TigerTree {
    leaf: Vec<u8>,
    stack: Vec<(u32, [u8; HASH_LEN])>,
    any: bool,
}

impl Default for TigerTree {
    fn default() -> Self {
        Self::new()
    }
}

impl TigerTree {
    pub fn new() -> Self {
        Self {
            leaf: Vec::with_capacity(LEAF_BYTES),
            stack: Vec::new(),
            any: false,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            if self.leaf.len() == LEAF_BYTES {
                self.push_leaf();
            }
            let take = (LEAF_BYTES - self.leaf.len()).min(data.len());
            self.leaf.extend_from_slice(&data[..take]);
            data = &data[take..];
        }
    }

    fn push_leaf(&mut self) {
        let mut hasher = Tiger::new();
        hasher.update([0u8]);
        hasher.update(&self.leaf);
        self.leaf.clear();
        self.any = true;
        let mut node: [u8; HASH_LEN] = hasher.finalize().into();
        let mut level = 0;
        while self.stack.last().is_some_and(|(top, _)| *top == level) {
            let (_, left) = self.stack.pop().expect("checked above");
            node = Self::join(&left, &node);
            level += 1;
        }
        self.stack.push((level, node));
    }

    fn join(left: &[u8; HASH_LEN], right: &[u8; HASH_LEN]) -> [u8; HASH_LEN] {
        let mut hasher = Tiger::new();
        hasher.update([1u8]);
        hasher.update(left);
        hasher.update(right);
        hasher.finalize().into()
    }

    pub fn finalize(mut self) -> [u8; HASH_LEN] {
        if !self.leaf.is_empty() || !self.any {
            self.push_leaf();
        }
        let (_, mut root) = self.stack.pop().expect("at least one leaf");
        while let Some((_, left)) = self.stack.pop() {
            root = Self::join(&left, &root);
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root_of(data: &[u8]) -> String {
        let mut tree = TigerTree::new();
        for chunk in data.chunks(700) {
            tree.update(chunk);
        }
        base32(&tree.finalize())
    }

    #[test]
    fn tree_hash_matches_the_published_test_vectors() {
        assert_eq!(root_of(b""), "LWPNACQDBZRYXW3VHJVCJ64QBZNGHOHHHZWCLNQ");
        assert_eq!(root_of(&[0]), "VK54ZIEEVTWNAUI5D5RDFIL37LX2IQNSTAXFKSA");
        assert_eq!(
            root_of(&[b'A'; 1024]),
            "L66Q4YVNAFWVS23X2HJIRA5ZJ7WXR3F26RSASFA"
        );
        assert_eq!(
            root_of(&[b'A'; 1025]),
            "PZMRYHGY6LTBEH63ZWAHDORHSYTLO4LEFUIKHWY"
        );
    }

    #[test]
    fn tree_hash_does_not_depend_on_how_the_data_is_fed() {
        let data: Vec<u8> = (0..10_000).map(|i| (i * 31 + 7) as u8).collect();
        let mut whole = TigerTree::new();
        whole.update(&data);
        let mut pieces = TigerTree::new();
        for chunk in data.chunks(333) {
            pieces.update(chunk);
        }
        assert_eq!(whole.finalize(), pieces.finalize());
        let mut exact = TigerTree::new();
        exact.update(&data[..3072]);
        let mut split = TigerTree::new();
        split.update(&data[..1024]);
        split.update(&data[1024..3072]);
        assert_eq!(exact.finalize(), split.finalize());
    }

    #[test]
    fn values_are_escaped_and_restored() {
        assert_eq!(escape("a b\\c\nd"), "a\\sb\\\\c\\nd");
        assert_eq!(unescape("a\\sb\\\\c\\nd").as_deref(), Some("a b\\c\nd"));
        assert_eq!(unescape("bad\\x"), None);
        assert_eq!(unescape("dangling\\"), None);
    }

    #[test]
    fn messages_are_read_by_type() {
        let hub = Message::parse("ISID AAAB\n").unwrap();
        assert_eq!((hub.kind, hub.command.as_str()), ('I', "SID"));
        assert_eq!(hub.params, vec!["AAAB"]);

        let info = Message::parse("BINF AAAC IDXYZ NIsome\\snick I41.2.3.4 SUTCP4,ADC0").unwrap();
        assert_eq!(info.from.as_deref(), Some("AAAC"));
        assert_eq!(info.named("NI"), Some("some nick"));
        assert_eq!(info.named("I4"), Some("1.2.3.4"));
        assert_eq!(info.named("U4"), None);

        let result =
            Message::parse("DRES AAAC AAAB FN/share/a\\sfile.iso SI42 SL1 TO77 TRABC").unwrap();
        assert_eq!(
            (result.from.as_deref(), result.to.as_deref()),
            (Some("AAAC"), Some("AAAB"))
        );
        assert_eq!(result.named("FN"), Some("/share/a file.iso"));
        assert_eq!(result.named("TO"), Some("77"));

        let connect = Message::parse("DCTM AAAC AAAB ADC/1.0 3000 77").unwrap();
        assert_eq!(connect.params, vec!["ADC/1.0", "3000", "77"]);

        let feature = Message::parse("FSCH AAAC +TCP4 -NAT0 ANubuntu TO1").unwrap();
        assert_eq!(feature.params, vec!["ANubuntu", "TO1"]);

        let status = Message::parse("CSTA 153 Slots\\sfull").unwrap();
        assert_eq!(status.params, vec!["153", "Slots full"]);
        assert_eq!(status.named_after(2, "FC"), None);

        for bad in ["", "ISI", "XSID AAAB", "BINF", "DRES AAAC", "ISTA 1 bad\\q"] {
            assert_eq!(Message::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn lines_are_built_with_escaped_parameters() {
        assert_eq!(
            line("BINF", &["AAAB"], &["NIa b".to_string(), "SL0".to_string()]),
            "BINF AAAB NIa\\sb SL0\n"
        );
        assert_eq!(
            line("HSUP", &[], &["ADBASE".into(), "ADTIGR".into()]),
            "HSUP ADBASE ADTIGR\n"
        );
    }

    #[test]
    fn client_ids_are_the_tiger_hash_of_the_private_id() {
        let pid = [7u8; HASH_LEN];
        let cid = tiger(&pid);
        assert_eq!(base32(&cid).len(), 39);
        assert_eq!(base32_hash(&base32(&cid)), Some(cid));
        assert_eq!(base32_hash(&base32(&cid).to_ascii_lowercase()), Some(cid));
        assert_eq!(base32_hash("ABC"), None);
        assert_eq!(base32_hash("not base32 at all!"), None);
        let hex: String = tiger(b"").iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "3293ac630c13f0245f92bbb1766e16167a4e58492dde73f3");
    }
}
