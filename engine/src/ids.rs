//! Spotify's ids and picture names as the bytes they stand for: an id's 22 letters are 16 bytes, a picture's
//! 40 hex digits are 20. Only a text that comes back exactly the same is turned into bytes.

const LETTERS: &[u8; 62] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// The 16 bytes of an id written in 22 letters, as Spotify writes them.
pub fn id(text: &str) -> Option<[u8; 16]> {
    if text.len() != 22 {
        return None;
    }
    let mut n: u128 = 0;
    for b in text.bytes() {
        let digit = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'z' => b - b'a' + 10,
            b'A'..=b'Z' => b - b'A' + 36,
            _ => return None,
        };
        n = n.checked_mul(62)?.checked_add(u128::from(digit))?;
    }
    Some(n.to_be_bytes())
}

/// The id's 22 letters.
pub fn id_text(id: &[u8; 16]) -> [u8; 22] {
    let mut n = u128::from_be_bytes(*id);
    let mut text = [b'0'; 22];
    for at in text.iter_mut().rev() {
        *at = LETTERS[(n % 62) as usize];
        n /= 62;
    }
    text
}

/// The 20 bytes of a picture's name in lowercase hex.
pub fn picture(text: &str) -> Option<[u8; 20]> {
    let text = text.as_bytes();
    if text.len() != 40 {
        return None;
    }
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let mut bytes = [0; 20];
    for (i, pair) in text.as_chunks::<2>().0.iter().enumerate() {
        bytes[i] = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(bytes)
}

pub fn picture_text(bytes: &[u8; 20]) -> [u8; 40] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = [0; 40];
    for (i, b) in bytes.iter().enumerate() {
        text[2 * i] = HEX[usize::from(b >> 4)];
        text[2 * i + 1] = HEX[usize::from(b & 15)];
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_pictures_come_back_the_same_and_nothing_else_is_taken() {
        for text in ["0DiWol3AO6WpXZgp0goxAV", "0000000000000000000000", "6ZzZzZzZzZzZzZzZzZzZzZ", "4tZwfgrHOc3mvqYlEYSvVi"] {
            let bytes = id(text).unwrap();
            assert_eq!(std::str::from_utf8(&id_text(&bytes)).unwrap(), text);
        }
        // The same as librespot reads them.
        let spotify = librespot_core::SpotifyId::from_base62("0DiWol3AO6WpXZgp0goxAV").unwrap();
        assert_eq!(id("0DiWol3AO6WpXZgp0goxAV"), Some(spotify.to_raw()));
        // Too long, too short, a letter outside, and more than 16 bytes hold.
        for text in ["0DiWol3AO6WpXZgp0goxAVx", "0DiWol3AO6WpXZgp0goxA", "0DiWol3AO6WpXZgp0goxA-", "zzzzzzzzzzzzzzzzzzzzzz", ""] {
            assert_eq!(id(text), None, "{text}");
        }
        let name = "ab67616d00001e02aabbccddeeff001122334455";
        assert_eq!(std::str::from_utf8(&picture_text(&picture(name).unwrap())).unwrap(), name);
        // Capitals would come back small, so they stay text.
        for text in ["AB67616d00001e02aabbccddeeff001122334455", "ab67616d00001e02aabbccddeeff00112233445", "ab67616d00001e02aabbccddeeff00112233445g"] {
            assert_eq!(picture(text), None, "{text}");
        }
    }
}
