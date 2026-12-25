use std::io;
use std::net::IpAddr;
use std::sync::Arc;

use bytes::{Buf, Bytes, BytesMut};

use super::accept::KnownInfoHash;
use super::link::{Link, RecvHalf};
use crate::core::Id20;
use crate::wire::mse::{self, DhKeys, MseRc4, DH_LEN};
use crate::wire::{Handshake, HANDSHAKE_LEN};

const MAX_PAD: usize = 512;
// Yb and PadB, then the 8 byte VC the reply starts with
const REPLY_SCAN_LIMIT: usize = 1100;
// PadA and the hashes, plus room for what a peer pipelines behind them
const REQ1_SCAN_LIMIT: usize = MAX_PAD + 20 + 20 + 8 + 4 + 2 + MAX_PAD + HANDSHAKE_LEN + 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EncryptionPolicy {
    PlaintextOnly,
    #[default]
    Prefer,
    PreferEncrypted,
    RequireEncryption,
}

pub type ExtHandshakeBuilder = Arc<dyn Fn(IpAddr) -> Bytes + Send + Sync>;

pub(super) struct Negotiated {
    pub(super) link: Link,
    pub(super) remote: Handshake,
    pub(super) encrypted: bool,
}

impl Negotiated {
    pub(super) async fn send_ext_handshake(
        &mut self,
        peer_ip: IpAddr,
        builder: Option<&ExtHandshakeBuilder>,
    ) -> io::Result<()> {
        match builder {
            Some(build) if self.remote.has_ext_protocol() => {
                self.link.send.send(build(peer_ip).to_vec()).await
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct TerminalDialError(&'static str);

pub(super) fn terminal_dial_error(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, TerminalDialError(message))
}

pub(super) fn alternate_dial_cannot_help(err: &io::Error) -> bool {
    err.get_ref()
        .is_some_and(|inner| inner.is::<TerminalDialError>())
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

async fn read_handshake(recv: &mut RecvHalf, cipher: Option<&mut MseRc4>) -> io::Result<Handshake> {
    let mut bytes = recv.take(HANDSHAKE_LEN).await?;
    if let Some(cipher) = cipher {
        cipher.apply_keystream(&mut bytes);
    }
    parse_handshake(&bytes)
}

fn parse_handshake(bytes: &[u8]) -> io::Result<Handshake> {
    let bytes = bytes
        .first_chunk::<HANDSHAKE_LEN>()
        .ok_or_else(|| invalid("ia shorter than bt handshake"))?;
    Handshake::parse(bytes).map_err(|e| invalid(e.to_string()))
}

async fn read_encrypted(
    recv: &mut RecvHalf,
    cipher: &mut MseRc4,
    len: usize,
) -> io::Result<BytesMut> {
    let mut bytes = recv.take(len).await?;
    cipher.apply_keystream(&mut bytes);
    Ok(bytes)
}

fn pad_length(high: u8, low: u8) -> io::Result<usize> {
    let len = usize::from(u16::from_be_bytes([high, low]));
    if len > MAX_PAD {
        return Err(invalid("mse pad too long"));
    }
    Ok(len)
}

async fn shared_secret(keys: DhKeys, theirs: &[u8]) -> io::Result<[u8; DH_LEN]> {
    let theirs: [u8; DH_LEN] = theirs.try_into().map_err(|_| invalid("short DH key"))?;
    tokio::task::spawn_blocking(move || keys.shared_secret(&theirs))
        .await
        .map_err(io::Error::other)?
}

async fn new_keys() -> io::Result<DhKeys> {
    tokio::task::spawn_blocking(DhKeys::generate)
        .await
        .map_err(io::Error::other)
}

fn public_key_with_pad(keys: &DhKeys) -> Vec<u8> {
    let mut out = keys.public_be.to_vec();
    out.extend_from_slice(&mse::gen_pad(MAX_PAD));
    out
}

pub(super) async fn connect_plaintext(mut link: Link, ours: Handshake) -> io::Result<Negotiated> {
    link.send.send(ours.to_bytes().to_vec()).await?;
    let remote = read_handshake(&mut link.recv, None).await?;
    if remote.info_hash != ours.info_hash {
        return Err(terminal_dial_error("info hash mismatch"));
    }
    Ok(Negotiated {
        link,
        remote,
        encrypted: false,
    })
}

pub(super) async fn connect_mse(
    mut link: Link,
    ours: Handshake,
    require_rc4: bool,
) -> io::Result<Negotiated> {
    let keys = new_keys().await?;
    link.send.send(public_key_with_pad(&keys)).await?;
    let theirs = link.recv.take(DH_LEN).await?;
    let s = shared_secret(keys, &theirs).await?;

    let skey = ours.info_hash.0;
    let mut encrypt = mse::init_rc4(&mse::rc4_key(b"keyA", &s, &skey));
    let key_b = mse::rc4_key(b"keyB", &s, &skey);
    let mut decrypt = mse::init_rc4(&key_b);

    let mut provide = mse::crypto::RC4;
    if !require_rc4 {
        provide |= mse::crypto::PLAINTEXT;
    }
    let mut payload =
        mse::build_initiator_payload(provide, &mse::gen_pad(MAX_PAD), &ours.to_bytes());
    encrypt.apply_keystream(&mut payload);
    let mut request = mse::req1(&s).to_vec();
    request.extend_from_slice(&mse::xor20(&mse::req2(&skey), &mse::req3(&s)));
    request.extend_from_slice(&payload);
    link.send.send(request).await?;

    let mut vc = mse::VC;
    mse::init_rc4(&key_b).apply_keystream(&mut vc);
    let at = link.recv.find(&vc, REPLY_SCAN_LIMIT).await?;
    link.recv.buf.advance(at);
    let head = read_encrypted(&mut link.recv, &mut decrypt, 14).await?;
    let select = u32::from_be_bytes([head[8], head[9], head[10], head[11]]);
    let pad = pad_length(head[12], head[13])?;
    read_encrypted(&mut link.recv, &mut decrypt, pad).await?;

    let rc4 = if select & mse::crypto::RC4 != 0 {
        true
    } else if select & mse::crypto::PLAINTEXT == 0 {
        return Err(invalid(format!(
            "peer returned unsupported crypto_select {select:#x}"
        )));
    } else if require_rc4 {
        return Err(invalid(
            "peer selected plaintext but policy requires encryption",
        ));
    } else {
        false
    };

    let remote = read_handshake(&mut link.recv, rc4.then_some(&mut decrypt)).await?;
    if remote.info_hash != ours.info_hash {
        return Err(terminal_dial_error("info hash mismatch after mse"));
    }
    if rc4 {
        decrypt.apply_keystream(&mut link.recv.buf);
        link.recv.cipher = Some(decrypt);
        link.send.cipher = Some(encrypt);
    }
    Ok(Negotiated {
        link,
        remote,
        encrypted: rc4,
    })
}

fn reply_to(known: &KnownInfoHash, our_peer_id: Id20) -> Vec<u8> {
    Handshake::new_with_features(
        known.info_hash,
        our_peer_id,
        known.advertise_v2,
        known.advertise_dht,
    )
    .to_bytes()
    .to_vec()
}

pub(super) async fn accept_plaintext(
    mut link: Link,
    our_peer_id: Id20,
    known: &[KnownInfoHash],
) -> io::Result<(Negotiated, &KnownInfoHash)> {
    let remote = read_handshake(&mut link.recv, None).await?;
    let ours = known
        .iter()
        .find(|known| known.info_hash == remote.info_hash)
        .ok_or_else(|| invalid("unknown info hash"))?;
    link.send.send(reply_to(ours, our_peer_id)).await?;
    let negotiated = Negotiated {
        link,
        remote,
        encrypted: false,
    };
    Ok((negotiated, ours))
}

pub(super) async fn accept_mse(
    mut link: Link,
    our_peer_id: Id20,
    known: &[KnownInfoHash],
    policy: EncryptionPolicy,
) -> io::Result<(Negotiated, &KnownInfoHash)> {
    if known.is_empty() {
        return Err(invalid("mse: no torrents hosted"));
    }
    let theirs = link.recv.take(DH_LEN).await?;
    let keys = new_keys().await?;
    link.send.send(public_key_with_pad(&keys)).await?;
    let s = shared_secret(keys, &theirs).await?;

    let req1 = mse::req1(&s);
    let at = link.recv.find(&req1, REQ1_SCAN_LIMIT).await?;
    link.recv.buf.advance(at + req1.len());
    let req23 = link.recv.take(20).await?;
    let req3 = mse::req3(&s);
    let ours = known
        .iter()
        .find(|known| mse::xor20(&mse::req2(&known.info_hash.0), &req3) == req23[..])
        .ok_or_else(|| invalid("mse: unknown info hash"))?;
    let skey = ours.info_hash;

    let mut decrypt = mse::init_rc4(&mse::rc4_key(b"keyA", &s, &skey.0));
    let mut encrypt = mse::init_rc4(&mse::rc4_key(b"keyB", &s, &skey.0));
    let head = read_encrypted(&mut link.recv, &mut decrypt, 14).await?;
    if head[..8] != mse::VC {
        return Err(invalid("mse: vc mismatch after req2 resolve"));
    }
    let provide = u32::from_be_bytes([head[8], head[9], head[10], head[11]]);
    let pad = pad_length(head[12], head[13])?;
    let tail = read_encrypted(&mut link.recv, &mut decrypt, pad + 2).await?;
    let ia_len = usize::from(u16::from_be_bytes([tail[pad], tail[pad + 1]]));
    let ia = read_encrypted(&mut link.recv, &mut decrypt, ia_len).await?;

    let rc4 = if provide & mse::crypto::RC4 != 0 {
        true
    } else if policy != EncryptionPolicy::RequireEncryption && provide & mse::crypto::PLAINTEXT != 0
    {
        false
    } else {
        return Err(invalid(format!(
            "no acceptable crypto (provide={provide:#x})"
        )));
    };

    let select = if rc4 {
        mse::crypto::RC4
    } else {
        mse::crypto::PLAINTEXT
    };
    let mut reply = mse::build_responder_payload(select, &mse::gen_pad(MAX_PAD));
    encrypt.apply_keystream(&mut reply);
    link.send.send(reply).await?;

    let from_ia = if ia.is_empty() {
        None
    } else {
        Some(parse_handshake(&ia)?)
    };
    if from_ia.is_some_and(|hs| hs.info_hash != skey) {
        return Err(invalid("info hash mismatch between req2 and ia"));
    }
    link.send.cipher = rc4.then_some(encrypt);
    link.send.send(reply_to(ours, our_peer_id)).await?;
    let remote = match from_ia {
        Some(hs) => hs,
        None => read_handshake(&mut link.recv, rc4.then_some(&mut decrypt)).await?,
    };
    if remote.info_hash != skey {
        return Err(invalid("info hash mismatch in deferred handshake"));
    }

    if rc4 {
        decrypt.apply_keystream(&mut link.recv.buf);
        link.recv.cipher = Some(decrypt);
    }
    // Whatever followed the handshake inside the IA comes before the rest of the stream
    if ia.len() > HANDSHAKE_LEN {
        let mut buf = BytesMut::from(&ia[HANDSHAKE_LEN..]);
        buf.unsplit(std::mem::take(&mut link.recv.buf));
        link.recv.buf = buf;
    }
    let negotiated = Negotiated {
        link,
        remote,
        encrypted: rc4,
    };
    Ok((negotiated, ours))
}
