//! The code that connects a phone (docs/mobile-spec.md 4.3). Only in memory.

use std::time::Duration;

use super::CodeState;
use super::link::Now;

/// Crockford's: no `I L O U`, which are misread.
const LETTERS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const LEN: usize = 8;
pub(super) const LIFE: Duration = Duration::from_secs(5 * 60);
const MAX_WRONG: u32 = 20;

#[derive(Default)]
pub(super) struct Codes {
    live: Option<Live>,
    too_many: bool,
}

struct Live {
    letters: [u8; LEN],
    made: Now,
    wrong: u32,
}

impl Live {
    /// By both clocks: the steady one can stand still while the PC sleeps, and the wall clock can
    /// be set back.
    fn over(&self, now: Now) -> bool {
        now.steady.saturating_duration_since(self.made.steady) >= LIFE
            || now.wall_ms.saturating_sub(self.made.wall_ms) >= LIFE.as_millis() as i64
    }
}

impl Codes {
    /// The one code there is from now on. `random`: 40 bits, five for each letter, so none is
    /// likelier than another.
    pub(super) fn make(&mut self, random: [u8; 5], now: Now) -> String {
        let bits = random.iter().fold(0u64, |bits, byte| bits << 8 | u64::from(*byte));
        let letters = std::array::from_fn(|i| LETTERS[(bits >> (5 * (LEN - 1 - i)) & 31) as usize]);
        *self = Self { live: Some(Live { letters, made: now, wrong: 0 }), too_many: false };
        letters.iter().map(|b| *b as char).collect()
    }

    pub(super) fn drop_code(&mut self) {
        *self = Self::default();
    }

    /// Whether `typed` is the code, which is then used up. Without a code nothing is compared or
    /// counted.
    pub(super) fn take(&mut self, typed: &str, now: Now) -> bool {
        self.live.take_if(|live| live.over(now));
        let Some(live) = &mut self.live else { return false };
        // `None` was typed wrong too: it counts, like any other try.
        let right = read(typed).is_some_and(|typed| crate::remote::ct_eq(&typed, &live.letters));
        if right {
            self.live = None;
            return true;
        }
        live.wrong += 1;
        if live.wrong >= MAX_WRONG {
            *self = Self { live: None, too_many: true };
        }
        false
    }

    pub(super) fn state(&self, now: Now) -> CodeState {
        match &self.live {
            Some(live) if !live.over(now) => CodeState::Waiting,
            _ if self.too_many => CodeState::TooManyTries,
            _ => CodeState::None,
        }
    }
}

/// What was typed, as the code's letters.
fn read(typed: &str) -> Option<[u8; LEN]> {
    let mut letters = [0; LEN];
    let mut n = 0;
    for c in typed.chars() {
        // Phones turn `-` into one of the others by themselves.
        if c.is_whitespace() || matches!(c, '-' | '\u{2010}'..='\u{2015}' | '\u{2212}') {
            continue;
        }
        let c = match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        };
        *letters.get_mut(n)? = *LETTERS.iter().find(|l| char::from(**l) == c)?;
        n += 1;
    }
    (n == LEN).then_some(letters)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn now() -> Now {
        Now { wall_ms: 1_800_000_000_000, steady: Instant::now() }
    }

    fn later(at: Now, steady: Duration, wall: Duration) -> Now {
        Now { wall_ms: at.wall_ms + wall.as_millis() as i64, steady: at.steady + steady }
    }

    #[test]
    fn every_five_bits_are_one_letter() {
        let mut codes = Codes::default();
        assert_eq!(codes.make([0; 5], now()), "00000000");
        assert_eq!(codes.make([0xff; 5], now()), "ZZZZZZZZ");
        // 00001 00010 00011 00100 00101 00110 00111 01000
        assert_eq!(codes.make([0x08, 0x86, 0x42, 0x98, 0xe8], now()), "12345678");
        assert!(LETTERS.iter().all(|l| !b"ILOU".contains(l)));
    }

    #[test]
    fn a_code_is_read_however_it_is_typed() {
        let code = |typed: &str| read(typed).map(|l| String::from_utf8(l.to_vec()).unwrap());
        for typed in ["K7QM-3XWD", "k7qm3xwd", " k7 qm\u{2014}3x-wd\n", "K7QM\u{a0}3XWD"] {
            assert_eq!(code(typed).as_deref(), Some("K7QM3XWD"), "{typed:?}");
        }
        assert_eq!(code("oOiI-lL00").as_deref(), Some("00111100"));
        for typed in ["", "K7QM3XW", "K7QM3XWDD", "K7QM3XWU", "K7QM3XW한", "K7QM3XW!"] {
            assert_eq!(code(typed), None, "{typed:?}");
        }
    }

    #[test]
    fn a_code_works_once_and_for_five_minutes_by_either_clock() {
        let (mut codes, t) = (Codes::default(), now());
        let sec = Duration::from_secs;
        assert_eq!(codes.state(t), CodeState::None);
        let code = codes.make([7; 5], t);
        assert_eq!(codes.state(t), CodeState::Waiting);
        assert!(codes.take(&code, later(t, sec(299), sec(299))));
        assert!(!codes.take(&code, t), "once");
        assert_eq!(codes.state(t), CodeState::None);

        // Asleep, the steady clock can stand still; the wall clock can be set back.
        for (steady, wall) in [(301, 301), (1, 301), (301, 1)] {
            let code = codes.make([7; 5], t);
            let late = later(t, sec(steady), sec(wall));
            assert_eq!(codes.state(late), CodeState::None);
            assert!(!codes.take(&code, late), "{steady} {wall}");
        }

        let old = codes.make([7; 5], t);
        let new = codes.make([8; 5], t);
        assert!(!codes.take(&old, t), "a new code takes the old one's place");
        assert!(codes.take(&new, t));
        let code = codes.make([7; 5], t);
        codes.drop_code();
        assert!(!codes.take(&code, t));
    }

    #[test]
    fn twenty_wrong_tries_end_a_code() {
        let (mut codes, t) = (Codes::default(), now());
        for _ in 0..50 {
            assert!(!codes.take("00000000", t));
        }
        assert_eq!(codes.state(t), CodeState::None, "nothing to count without a code");
        let code = codes.make([7; 5], t);
        for typed in std::iter::repeat_n(["00000000", "", "U"], 7).flatten().take(19) {
            assert!(!codes.take(typed, t));
        }
        assert_eq!(codes.state(t), CodeState::Waiting);
        let mut other = Codes::default();
        other.make([7; 5], t);
        (0..19).for_each(|_| assert!(!other.take("00000000", t)));
        assert!(other.take(&code, t), "19 are not too many");

        assert!(!codes.take("00000000", t));
        assert_eq!(codes.state(t), CodeState::TooManyTries);
        assert!(!codes.take(&code, t));
        codes.make([7; 5], t);
        assert_eq!(codes.state(t), CodeState::Waiting);
    }
}
