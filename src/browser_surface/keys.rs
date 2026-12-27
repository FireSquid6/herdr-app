use browser_surface::message::flags;
use gpui::{Keystroke, Modifiers};

const NAMED: [(&str, i32); 27] = [
    ("backspace", 8),
    ("tab", 9),
    ("enter", 13),
    ("pause", 19),
    ("caps_lock", 20),
    ("escape", 27),
    ("space", 32),
    ("pageup", 33),
    ("pagedown", 34),
    ("end", 35),
    ("home", 36),
    ("left", 37),
    ("up", 38),
    ("right", 39),
    ("down", 40),
    ("print", 44),
    ("insert", 45),
    ("delete", 46),
    ("menu", 93),
    ("multiply", 106),
    ("add", 107),
    ("subtract", 109),
    ("decimal", 110),
    ("divide", 111),
    ("num_lock", 144),
    ("scroll_lock", 145),
    ("begin", 12),
];
const DIGITS: &str = ")!@#$%^&*(";
const SYMBOLS: [(&str, i32); 11] = [
    (";:", 186),
    ("=+", 187),
    (",<", 188),
    ("-_", 189),
    (".>", 190),
    ("/?", 191),
    ("`~", 192),
    ("[{", 219),
    ("\\|", 220),
    ("]}", 221),
    ("'\"", 222),
];

pub fn code(key: &str) -> i32 {
    let mut characters = key.chars();
    if let (Some(character), None) = (characters.next(), characters.next()) {
        if character.is_ascii_alphanumeric() {
            return character.to_ascii_uppercase() as i32;
        }
        if let Some(digit) = DIGITS.find(character) {
            return '0' as i32 + digit as i32;
        }
        return SYMBOLS.iter().find(|(pair, _)| pair.contains(character)).map_or(0, |(_, code)| *code);
    }
    if let Some(number) = key.strip_prefix('f').and_then(|number| number.parse::<i32>().ok()).filter(|number| (1..=24).contains(number)) {
        return 111 + number;
    }
    NAMED.iter().find(|(name, _)| *name == key).map_or(0, |(_, code)| *code)
}

pub fn modifiers(modifiers: &Modifiers) -> u32 {
    [
        (modifiers.shift, flags::SHIFT),
        (modifiers.control, flags::CONTROL),
        (modifiers.alt, flags::ALT),
        (modifiers.platform, flags::PLATFORM),
    ]
    .into_iter()
    .filter(|(held, _)| *held)
    .fold(0, |all, (_, flag)| all | flag)
}

pub fn changed(before: &Modifiers, after: &Modifiers) -> impl Iterator<Item = (bool, i32)> {
    [
        (before.shift, after.shift, 16),
        (before.control, after.control, 17),
        (before.alt, after.alt, 18),
        (before.platform, after.platform, 91),
    ]
    .into_iter()
    .filter(|(before, after, _)| before != after)
    .map(|(_, after, code)| (after, code))
}

#[derive(Debug, PartialEq)]
pub enum Press {
    Mod,
    Paste,
    Key { character: u16 },
    Text(String),
}

pub fn press(keystroke: &Keystroke) -> Press {
    let Modifiers { control, alt, shift, platform, .. } = keystroke.modifiers;
    let command = control || platform;
    let key = keystroke.key.as_str();
    let browser = match key {
        "l" => command && !alt && !shift,
        "r" | "c" | "x" => command && !alt,
        "f5" => true,
        "left" | "right" => alt && !command,
        "insert" => command && !alt && !shift,
        _ => false,
    };
    if browser {
        return Press::Mod;
    }
    if (key == "v" && command && !alt) || (key == "insert" && shift && !command && !alt) {
        return Press::Paste;
    }
    if key == "enter" {
        return Press::Key { character: 13 };
    }
    let typed = keystroke.key_char.as_deref().filter(|_| !command && !alt).unwrap_or_default();
    let mut units = typed.encode_utf16();
    match (units.next(), units.next()) {
        (Some(character), None) if character >= 32 && character != 127 => Press::Key { character },
        (Some(_), Some(_)) => Press::Text(typed.to_owned()),
        _ => Press::Key { character: 0 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(key: &str, typed: Option<&str>, modifiers: Modifiers) -> Keystroke {
        Keystroke { key: key.into(), key_char: typed.map(str::to_owned), modifiers, ..Default::default() }
    }

    #[test]
    fn keys_have_the_codes_pages_expect() {
        let expected = [("a", 65), ("7", 55), ("&", 55), (")", 48), ("?", 191), ("f5", 116), ("f24", 135), ("pagedown", 34), ("é", 0), ("f", 70), ("nonsense", 0)];
        for (key, value) in expected {
            assert_eq!(code(key), value, "{key}");
        }
    }

    #[test]
    fn browser_shortcuts_stay_with_the_pane_and_the_rest_reach_the_page() {
        let control = Modifiers::control();
        let alt = Modifiers::alt();
        for (key, modifiers) in [("l", control), ("r", control), ("c", control), ("x", control), ("f5", Modifiers::none()), ("left", alt)] {
            assert_eq!(press(&stroke(key, None, modifiers)), Press::Mod, "{key}");
        }
        assert_eq!(press(&stroke("v", None, control)), Press::Paste);
        assert_eq!(press(&stroke("insert", None, Modifiers::shift())), Press::Paste);
        assert_eq!(press(&stroke("a", None, control)), Press::Key { character: 0 });
        assert_eq!(press(&stroke("left", None, control)), Press::Key { character: 0 });
        assert_eq!(press(&stroke("a", Some("A"), Modifiers::shift())), Press::Key { character: 65 });
        assert_eq!(press(&stroke("enter", Some("\n"), Modifiers::none())), Press::Key { character: 13 });
        assert_eq!(press(&stroke("tab", Some("\t"), Modifiers::none())), Press::Key { character: 0 });
        assert_eq!(press(&stroke("space", Some(" "), Modifiers::none())), Press::Key { character: 32 });
        assert_eq!(press(&stroke("x", Some("😀"), Modifiers::none())), Press::Text("😀".into()));
    }

    #[test]
    fn modifier_changes_become_key_presses() {
        let held: Vec<_> = changed(&Modifiers::none(), &Modifiers { shift: true, alt: true, ..Default::default() }).collect();
        assert_eq!(held, [(true, 16), (true, 18)]);
        assert_eq!(changed(&Modifiers::shift(), &Modifiers::none()).collect::<Vec<_>>(), [(false, 16)]);
    }
}
