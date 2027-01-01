//! Keys and packet protection as OpenVPN defines them.

use aes::cipher::{KeyIvInit, StreamCipher};
use hmac::{KeyInit, Mac};
use ring::{aead, hmac as rh};

use crate::config::Wrap;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cipher {
    Aes128Gcm,
    Aes256Gcm,
    ChaCha20,
}

impl Cipher {
    pub fn from_name(n: &str) -> Option<Cipher> {
        match n.trim_start_matches('?').to_ascii_uppercase().as_str() {
            "AES-128-GCM" => Some(Cipher::Aes128Gcm),
            "AES-256-GCM" => Some(Cipher::Aes256Gcm),
            "CHACHA20-POLY1305" => Some(Cipher::ChaCha20),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Cipher::Aes128Gcm => "AES-128-GCM",
            Cipher::Aes256Gcm => "AES-256-GCM",
            Cipher::ChaCha20 => "CHACHA20-POLY1305",
        }
    }

    fn ring(self) -> &'static aead::Algorithm {
        match self {
            Cipher::Aes128Gcm => &aead::AES_128_GCM,
            Cipher::Aes256Gcm => &aead::AES_256_GCM,
            Cipher::ChaCha20 => &aead::CHACHA20_POLY1305,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Digest {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl Digest {
    pub fn from_name(n: &str) -> Option<Digest> {
        match n.to_ascii_uppercase().replace('-', "").as_str() {
            "SHA1" | "RSASHA1" => Some(Digest::Sha1),
            "SHA256" | "RSASHA256" => Some(Digest::Sha256),
            "SHA384" | "RSASHA384" => Some(Digest::Sha384),
            "SHA512" | "RSASHA512" => Some(Digest::Sha512),
            _ => None,
        }
    }

    fn ring(self) -> rh::Algorithm {
        match self {
            Digest::Sha1 => rh::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
            Digest::Sha256 => rh::HMAC_SHA256,
            Digest::Sha384 => rh::HMAC_SHA384,
            Digest::Sha512 => rh::HMAC_SHA512,
        }
    }

    fn len(self) -> usize {
        self.ring().digest_algorithm().output_len()
    }
}

/// The key derivation of TLS 1.0, which OpenVPN uses for its data keys.
pub fn tls1_prf(secret: &[u8], seed: &[&[u8]], out: &mut [u8]) {
    fn expand(mac: impl Fn(&[&[u8]]) -> Vec<u8>, seed: &[&[u8]], out: &mut [u8]) {
        let mut a = mac(seed);
        for chunk in out.chunks_mut(a.len()) {
            let mut parts: Vec<&[u8]> = vec![&a];
            parts.extend_from_slice(seed);
            for (o, b) in chunk.iter_mut().zip(mac(&parts)) {
                *o ^= b;
            }
            a = mac(&[&a]);
        }
    }
    out.fill(0);
    let half = secret.len().div_ceil(2);
    let (s1, s2) = (&secret[..half], &secret[secret.len() - half..]);
    let md5 = |parts: &[&[u8]]| {
        let mut m = <hmac::Hmac<md5::Md5> as KeyInit>::new_from_slice(s1)
            .expect("HMAC takes any key length");
        parts.iter().for_each(|p| m.update(p));
        m.finalize().into_bytes().to_vec()
    };
    let key = rh::Key::new(rh::HMAC_SHA1_FOR_LEGACY_USE_ONLY, s2);
    let sha1 = |parts: &[&[u8]]| ring_mac(&key, parts).as_ref().to_vec();
    expand(md5, seed, out);
    expand(sha1, seed, out);
}

fn ring_mac(key: &rh::Key, parts: &[&[u8]]) -> rh::Tag {
    let mut c = rh::Context::with_key(key);
    parts.iter().for_each(|p| c.update(p));
    c.sign()
}

/// Wraps control packets according to `tls-auth` or `tls-crypt`.
pub struct Wrapper {
    kind: Kind,
    packet_id: u32,
    time: u32,
}

enum Kind {
    None,
    Auth {
        send: rh::Key,
        recv: rh::Key,
        len: usize,
    },
    Crypt {
        send: ([u8; 32], rh::Key),
        recv: ([u8; 32], rh::Key),
    },
}

/// Opcode byte and session id, which are never encrypted.
const HEAD: usize = 9;

impl Wrapper {
    pub fn new(wrap: &Wrap, digest: Digest, unix_time: u32) -> Wrapper {
        // The shared key holds two sets of 64 bytes cipher and 64 bytes HMAC key.
        let mac = |k: &[u8; 256], set: usize, d: Digest| {
            let at = set * 128 + 64;
            rh::Key::new(d.ring(), &k[at..at + d.len()])
        };
        let kind = match wrap {
            Wrap::None => Kind::None,
            Wrap::Auth(k, dir) => {
                let (s, r) = match dir {
                    None => (0, 0),
                    Some(0) => (0, 1),
                    Some(_) => (1, 0),
                };
                Kind::Auth {
                    send: mac(k, s, digest),
                    recv: mac(k, r, digest),
                    len: digest.len(),
                }
            }
            Wrap::Crypt(k) => {
                let set = |i: usize| {
                    let mut c = [0; 32];
                    c.copy_from_slice(&k[i * 128..i * 128 + 32]);
                    (c, mac(k, i, Digest::Sha256))
                };
                Kind::Crypt {
                    send: set(1),
                    recv: set(0),
                }
            }
        };
        Wrapper {
            kind,
            packet_id: 0,
            time: unix_time,
        }
    }

    /// `plain` starts with the opcode and session id.
    pub fn wrap(&mut self, plain: &[u8]) -> Vec<u8> {
        self.packet_id += 1;
        let mut id = [0u8; 8];
        id[..4].copy_from_slice(&self.packet_id.to_be_bytes());
        id[4..].copy_from_slice(&self.time.to_be_bytes());
        let (head, rest) = plain.split_at(HEAD);
        let mut out = head.to_vec();
        match &self.kind {
            Kind::None => out.extend_from_slice(rest),
            Kind::Auth { send, .. } => {
                out.extend_from_slice(ring_mac(send, &[&id, head, rest]).as_ref());
                out.extend_from_slice(&id);
                out.extend_from_slice(rest);
            }
            Kind::Crypt {
                send: (key, mac), ..
            } => {
                let tag = ring_mac(mac, &[head, &id, rest]);
                out.extend_from_slice(&id);
                out.extend_from_slice(tag.as_ref());
                let at = out.len();
                out.extend_from_slice(rest);
                ctr(key, tag.as_ref(), &mut out[at..]);
            }
        }
        out
    }

    /// Check and remove the protection; `None` for a packet that fails it.
    pub fn unwrap(&self, packet: &[u8]) -> Option<Vec<u8>> {
        let (head, body) = packet.split_at_checked(HEAD)?;
        let mut out = head.to_vec();
        match &self.kind {
            Kind::None => out.extend_from_slice(body),
            Kind::Auth { recv, len, .. } => {
                let (tag, body) = body.split_at_checked(*len)?;
                let (id, rest) = body.split_at_checked(8)?;
                let signed = [id, head, rest].concat();
                rh::verify(recv, &signed, tag).ok()?;
                out.extend_from_slice(rest);
            }
            Kind::Crypt {
                recv: (key, mac), ..
            } => {
                let (id, body) = body.split_at_checked(8)?;
                let (tag, rest) = body.split_at_checked(32)?;
                let mut plain = rest.to_vec();
                ctr(key, tag, &mut plain);
                rh::verify(mac, &[head, id, &plain].concat(), tag).ok()?;
                out.append(&mut plain);
            }
        }
        Some(out)
    }
}

fn ctr(key: &[u8; 32], tag: &[u8], data: &mut [u8]) {
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&tag[..16]);
    ctr::Ctr128BE::<aes::Aes256>::new(&(*key).into(), &iv.into()).apply_keystream(data);
}

/// Protects the data packets of one negotiated key.
pub struct DataKeys {
    send: (aead::LessSafeKey, [u8; 8]),
    recv: (aead::LessSafeKey, [u8; 8]),
    sent: u32,
    newest: u32,
    /// Bit n: packet `newest - n` has been seen.
    window: u128,
}

pub const TAG: usize = 16;

impl DataKeys {
    /// `block` is the 256 bytes both sides derived.
    pub fn new(cipher: Cipher, block: &[u8; 256]) -> DataKeys {
        let set = |i: usize| {
            let k = &block[i * 128..i * 128 + 128];
            let alg = cipher.ring();
            let key = aead::UnboundKey::new(alg, &k[..alg.key_len()]).expect("length fits");
            let mut iv = [0; 8];
            iv.copy_from_slice(&k[64..72]);
            (aead::LessSafeKey::new(key), iv)
        };
        DataKeys {
            send: set(0),
            recv: set(1),
            sent: 0,
            newest: 0,
            window: 0,
        }
    }

    fn nonce(id: [u8; 4], iv: &[u8; 8]) -> aead::Nonce {
        let mut n = [0; 12];
        n[..4].copy_from_slice(&id);
        n[4..].copy_from_slice(iv);
        aead::Nonce::assume_unique_for_key(n)
    }

    /// `head` is the opcode and peer id. `None` once the key is used up.
    pub fn seal(&mut self, head: &[u8], data: &[u8]) -> Option<Vec<u8>> {
        // A nonce must never be used twice.
        self.sent = self.sent.checked_add(1)?;
        let id = self.sent.to_be_bytes();
        let mut out = Vec::with_capacity(head.len() + 4 + TAG + data.len());
        out.extend_from_slice(head);
        out.extend_from_slice(&id);
        // Only the newer packet form signs the opcode.
        let ad = if head.len() > 1 { &out[..] } else { &id[..] };
        let ad = aead::Aad::from(ad.to_vec());
        let at = out.len() + TAG;
        out.resize(at, 0);
        out.extend_from_slice(data);
        let tag = self
            .send
            .0
            .seal_in_place_separate_tag(Self::nonce(id, &self.send.1), ad, &mut out[at..])
            .ok()?;
        out[at - TAG..at].copy_from_slice(tag.as_ref());
        Some(out)
    }

    pub fn open(&mut self, packet: &[u8], head: usize) -> Option<Vec<u8>> {
        let id: [u8; 4] = packet.get(head..head + 4)?.try_into().ok()?;
        let at = head + 4;
        let (tag, body) = packet.get(at..)?.split_at_checked(TAG)?;
        let mut buf = Vec::with_capacity(body.len() + TAG);
        buf.extend_from_slice(body);
        buf.extend_from_slice(tag);
        let ad = if head > 1 { &packet[..at] } else { &id[..] };
        let nonce = Self::nonce(id, &self.recv.1);
        let len = self
            .recv
            .0
            .open_in_place(nonce, aead::Aad::from(ad), &mut buf)
            .ok()?
            .len();
        buf.truncate(len);
        // Only a genuine packet may move the window.
        self.fresh(u32::from_be_bytes(id)).then_some(buf)
    }

    fn fresh(&mut self, id: u32) -> bool {
        if id == 0 {
            return false;
        }
        if id > self.newest {
            let step = id - self.newest;
            self.window = self.window.checked_shl(step).unwrap_or(0) | 1;
            self.newest = id;
            return true;
        }
        let back = self.newest - id;
        if back >= 128 || self.window & (1 << back) != 0 {
            return false;
        }
        self.window |= 1 << back;
        true
    }

    pub fn nearly_used_up(&self) -> bool {
        self.sent > 0xf000_0000
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prf_matches_a_known_answer() {
        // Widely used test vector for the TLS 1.0 PRF.
        let secret = [0xabu8; 48];
        let mut out = [0u8; 104];
        tls1_prf(&secret, &[b"PRF Testvector", &[0xcd; 64]], &mut out);
        assert_eq!(
            out[..16],
            [
                0xd3, 0xd4, 0xd1, 0xe3, 0x49, 0xb5, 0xd5, 0x15, 0x04, 0x46, 0x66, 0xd5, 0x1d, 0xe3,
                0x2b, 0xab
            ]
        );
    }

    #[test]
    fn control_packets_survive_and_changes_are_noticed() {
        let mut k = [0u8; 256];
        for (i, b) in k.iter_mut().enumerate() {
            *b = i as u8;
        }
        // The other side uses the same key the other way round.
        let mut swapped = k;
        swapped.rotate_left(128);
        let pairs = [
            (Wrap::None, Wrap::None),
            (
                Wrap::Auth(Box::new(k), Some(1)),
                Wrap::Auth(Box::new(k), Some(0)),
            ),
            (Wrap::Auth(Box::new(k), None), Wrap::Auth(Box::new(k), None)),
            (Wrap::Crypt(Box::new(k)), Wrap::Crypt(Box::new(swapped))),
        ];
        for (i, (a, b)) in pairs.iter().enumerate() {
            let p = b"\x38sessionID and the rest";
            let mut sealed = Wrapper::new(a, Digest::Sha1, 7).wrap(p);
            let other = Wrapper::new(b, Digest::Sha1, 7);
            assert_eq!(other.unwrap(&sealed).as_deref(), Some(&p[..]), "{i}");
            assert_eq!(other.unwrap(&sealed[..5]), None);
            *sealed.last_mut().unwrap() ^= 1;
            assert!(i == 0 || other.unwrap(&sealed).is_none());
        }
    }

    #[test]
    fn data_packets_cannot_be_replayed() {
        let mut block = [1u8; 256];
        block[128..].fill(2);
        let mut a = DataKeys::new(Cipher::Aes128Gcm, &block);
        block.rotate_left(128);
        let mut b = DataKeys::new(Cipher::Aes128Gcm, &block);
        for head in [&[0x30][..], &[0x48, 0, 0, 1]] {
            let p1 = a.seal(head, b"one").unwrap();
            let p2 = a.seal(head, b"two").unwrap();
            assert_eq!(b.open(&p2, head.len()).unwrap(), b"two");
            assert_eq!(b.open(&p1, head.len()).unwrap(), b"one");
            assert!(b.open(&p1, head.len()).is_none());
            let mut bad = a.seal(head, b"three").unwrap();
            bad[head.len() + 5] ^= 1;
            assert!(b.open(&bad, head.len()).is_none());
        }
    }
}
