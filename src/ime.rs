//! Pure parts of the soft-keyboard bridge, testable without a device.

use gpui::{Autocapitalize, TextInputAction, TextInputConfiguration};
use std::ops::Range;

// android.text.InputType
const TYPE_CLASS_TEXT: i32 = 0x1;
const TYPE_TEXT_VARIATION_PASSWORD: i32 = 0x80;
const TYPE_TEXT_FLAG_CAP_CHARACTERS: i32 = 0x1000;
const TYPE_TEXT_FLAG_CAP_WORDS: i32 = 0x2000;
const TYPE_TEXT_FLAG_CAP_SENTENCES: i32 = 0x4000;
const TYPE_TEXT_FLAG_AUTO_CORRECT: i32 = 0x8000;
const TYPE_TEXT_FLAG_NO_SUGGESTIONS: i32 = 0x8_0000;

// android.view.inputmethod.EditorInfo
const IME_ACTION_GO: i32 = 2;
const IME_ACTION_SEARCH: i32 = 3;
const IME_ACTION_SEND: i32 = 4;
const IME_FLAG_NO_PERSONALIZED_LEARNING: i32 = 0x100_0000;
const IME_FLAG_NO_FULLSCREEN: i32 = 0x200_0000;
const IME_FLAG_NO_EXTRACT_UI: i32 = 0x1000_0000;

/// `InputType` flags for a field.
pub(crate) fn input_type(configuration: &TextInputConfiguration) -> i32 {
    if configuration.secure {
        return TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_PASSWORD;
    }
    let mut flags = TYPE_CLASS_TEXT;
    if configuration.autocorrect {
        flags |= TYPE_TEXT_FLAG_AUTO_CORRECT;
    }
    if !configuration.suggestions {
        flags |= TYPE_TEXT_FLAG_NO_SUGGESTIONS;
    }
    flags
        | match configuration.autocapitalize {
            Autocapitalize::None => 0,
            Autocapitalize::Words => TYPE_TEXT_FLAG_CAP_WORDS,
            Autocapitalize::Sentences => TYPE_TEXT_FLAG_CAP_SENTENCES,
            Autocapitalize::Characters => TYPE_TEXT_FLAG_CAP_CHARACTERS,
        }
}

/// `EditorInfo.imeOptions` for a field.
///
/// Fullscreen mode would cover the app with the hidden editor. `EditText` handles the Done, Next
/// and Previous actions itself, so Enter would never reach GPUI: those are shown as Go.
pub(crate) fn ime_options(configuration: &TextInputConfiguration) -> i32 {
    let action = match configuration.input_action {
        TextInputAction::Search => IME_ACTION_SEARCH,
        TextInputAction::Send => IME_ACTION_SEND,
        TextInputAction::Unspecified
        | TextInputAction::Enter
        | TextInputAction::Done
        | TextInputAction::Go
        | TextInputAction::Next
        | TextInputAction::Previous => IME_ACTION_GO,
    };
    let learning = if configuration.secure {
        IME_FLAG_NO_PERSONALIZED_LEARNING
    } else {
        0
    };
    action | learning | IME_FLAG_NO_FULLSCREEN | IME_FLAG_NO_EXTRACT_UI
}

/// Smallest replacement turning `old` into `new`: UTF-16 range in `old`, and its new text.
pub(crate) fn difference(old: &str, new: &str) -> (Range<usize>, String) {
    let old: Vec<char> = old.chars().collect();
    let new: Vec<char> = new.chars().collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let utf16 = |chars: &[char]| chars.iter().map(|c| c.len_utf16()).sum::<usize>();
    let start = utf16(&old[..prefix]);
    let end = start + utf16(&old[prefix..old.len() - suffix]);
    (start..end, new[prefix..new.len() - suffix].iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn difference_replays_edits_in_utf16() {
        for (old, new) in [
            ("", "a"),
            ("abc", ""),
            ("aa", "aaa"),
            ("aaa", "aa"),
            ("chao", "chào"),
            ("vieet", "việt"),
            ("một hai", "một ba hai"),
            ("x😀y", "x😀zy"),
            ("a😀", "a😁"),
        ] {
            let (range, inserted) = difference(old, new);
            let units: Vec<u16> = old.encode_utf16().collect();
            let mut result = units[..range.start].to_vec();
            result.extend(inserted.encode_utf16());
            result.extend(&units[range.end..]);
            assert_eq!(String::from_utf16_lossy(&result), new);
        }
        assert_eq!(difference("chao", "chào"), (2..3, "à".into()));
    }

    #[test]
    fn secure_fields_are_passwords_the_keyboard_must_not_learn() {
        let secure = TextInputConfiguration {
            secure: true,
            suggestions: true,
            autocorrect: true,
            autocapitalize: Autocapitalize::Sentences,
            ..Default::default()
        };
        assert_eq!(input_type(&secure), 0x81);
        assert_ne!(ime_options(&secure) & IME_FLAG_NO_PERSONALIZED_LEARNING, 0);

        let plain = TextInputConfiguration::default();
        assert_eq!(input_type(&plain) & TYPE_TEXT_VARIATION_PASSWORD, 0);
        assert_eq!(ime_options(&plain) & IME_FLAG_NO_PERSONALIZED_LEARNING, 0);
    }

    #[test]
    fn every_action_delivers_enter_and_avoids_fullscreen() {
        for input_action in [
            TextInputAction::Unspecified,
            TextInputAction::Enter,
            TextInputAction::Done,
            TextInputAction::Go,
            TextInputAction::Next,
            TextInputAction::Previous,
            TextInputAction::Search,
            TextInputAction::Send,
        ] {
            let options = ime_options(&TextInputConfiguration {
                input_action,
                ..Default::default()
            });
            assert!((IME_ACTION_GO..=IME_ACTION_SEND).contains(&(options & 0xff)));
            assert_ne!(options & IME_FLAG_NO_FULLSCREEN, 0);
        }
    }
}
