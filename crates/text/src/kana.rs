//! Matching kana against romaji, in Hepburn as well as keyboard spellings.

/// Distance from a katakana letter to its hiragana counterpart.
const KATAKANA_OFFSET: u32 = 0x60;

pub(crate) fn is_kana(c: char) -> bool {
    ('\u{3041}'..='\u{30ff}').contains(&c)
}

/// `c` with katakana letters turned into hiragana.
pub(crate) fn hiragana(c: char) -> char {
    match c {
        'ァ'..='ヶ' => char::from_u32(c as u32 - KATAKANA_OFFSET).unwrap_or(c),
        _ => c,
    }
}

/// Whether the hiragana `c` is a small letter that joins the kana before it.
fn is_small(c: char) -> bool {
    matches!(c, 'ぁ' | 'ぃ' | 'ぅ' | 'ぇ' | 'ぉ' | 'ゃ' | 'ゅ' | 'ょ')
}

/// The positions of `term` reached from `reached` by reading the kana at `text[at]`: alone,
/// and together with the kana after it.
pub(crate) fn advance(text: &[char], at: usize, term: &[char], reached: u128) -> (u128, u128) {
    let c = hiragana(text[at]);
    let pair = match text.get(at + 1).map(|&second| hiragana(second)) {
        Some(second) if is_small(second) => digraph(c, second),
        _ => &[],
    };
    let single = syllable(c);
    // Only these look back at the vowel before them.
    let previous = match c {
        'う' | 'お' | 'ー' => at.checked_sub(1).and_then(|at| vowel(hiragana(text[at]))),
        _ => None,
    };
    let (mut one, mut two) = (0, 0);
    let mut pending = reached;
    while pending != 0 {
        let j = pending.trailing_zeros() as usize;
        pending &= pending - 1;
        // Kana typed as such stay exact: only romaji leaves sounds out.
        if j > 0 && omissible(c, previous, term[j - 1]) {
            one |= 1 << j;
        }
        let rest = &term[j..];
        let Some(&query) = rest.first() else {
            continue;
        };
        if hiragana(query) == c {
            one |= 1 << (j + 1);
        }
        if !query.is_ascii_lowercase() {
            continue;
        }
        let doubled = c == 'っ'
            && rest.get(1).is_some_and(|&next| next == query || (query, next) == ('t', 'c'));
        let lengthened = c == 'ー'
            && previous.is_some_and(|vowel| query == vowel || (vowel, query) == ('o', 'u'));
        if doubled || lengthened {
            one |= 1 << (j + 1);
        }
        for reading in single {
            if let Some(len) = typed(reading, rest) {
                one |= 1 << (j + len);
            }
        }
        for reading in pair {
            if let Some(len) = typed(reading, rest) {
                two |= 1 << (j + len);
            }
        }
    }
    (one, two)
}

/// How much of `rest` spells `reading`. Only the end of the term may cut a reading short:
/// initials of one-consonant syllables would match far too much.
fn typed(reading: &str, rest: &[char]) -> Option<usize> {
    let len = reading.len().min(rest.len());
    reading.chars().zip(rest).all(|(a, &b)| a == b).then_some(len)
}

/// Whether romaji may leave `c` out after the letter `typed`: `っ`, `ー`, and the second
/// half of a long `o` or `u`.
fn omissible(c: char, previous: Option<char>, typed: char) -> bool {
    match c {
        'っ' | 'ー' => typed.is_ascii_lowercase(),
        'う' => matches!(typed, 'o' | 'u') && previous == Some(typed),
        'お' => typed == 'o' && previous == Some(typed),
        _ => false,
    }
}

/// The vowel the hiragana `c` ends in.
fn vowel(c: char) -> Option<char> {
    syllable(c).first()?.chars().last().filter(|c| matches!(c, 'a' | 'i' | 'u' | 'e' | 'o'))
}

/// Readings of one hiragana; `っ` and `ー` depend on their neighbors and have none.
fn syllable(c: char) -> &'static [&'static str] {
    match c {
        'あ' | 'ぁ' => &["a"],
        'い' | 'ぃ' => &["i"],
        'う' | 'ぅ' => &["u"],
        'え' | 'ぇ' => &["e"],
        'お' | 'ぉ' => &["o"],
        'か' | 'ゕ' => &["ka"],
        'き' => &["ki"],
        'く' => &["ku"],
        'け' | 'ゖ' => &["ke"],
        'こ' => &["ko"],
        'が' => &["ga"],
        'ぎ' => &["gi"],
        'ぐ' => &["gu"],
        'げ' => &["ge"],
        'ご' => &["go"],
        'さ' => &["sa"],
        'し' => &["shi", "si"],
        'す' => &["su"],
        'せ' => &["se"],
        'そ' => &["so"],
        'ざ' => &["za"],
        'じ' => &["ji", "zi"],
        'ず' => &["zu"],
        'ぜ' => &["ze"],
        'ぞ' => &["zo"],
        'た' => &["ta"],
        'ち' => &["chi", "ti"],
        'つ' => &["tsu", "tu"],
        'て' => &["te"],
        'と' => &["to"],
        'だ' => &["da"],
        'ぢ' => &["ji", "di"],
        'づ' => &["zu", "du"],
        'で' => &["de"],
        'ど' => &["do"],
        'な' => &["na"],
        'に' => &["ni"],
        'ぬ' => &["nu"],
        'ね' => &["ne"],
        'の' => &["no"],
        // `は`, `へ` and `を` sound different as particles.
        'は' => &["ha", "wa"],
        'ひ' => &["hi"],
        'ふ' => &["fu", "hu"],
        'へ' => &["he", "e"],
        'ほ' => &["ho"],
        'ば' => &["ba"],
        'び' => &["bi"],
        'ぶ' => &["bu"],
        'べ' => &["be"],
        'ぼ' => &["bo"],
        'ぱ' => &["pa"],
        'ぴ' => &["pi"],
        'ぷ' => &["pu"],
        'ぺ' => &["pe"],
        'ぽ' => &["po"],
        'ま' => &["ma"],
        'み' => &["mi"],
        'む' => &["mu"],
        'め' => &["me"],
        'も' => &["mo"],
        'や' | 'ゃ' => &["ya"],
        'ゆ' | 'ゅ' => &["yu"],
        'よ' | 'ょ' => &["yo"],
        'ら' => &["ra"],
        'り' => &["ri"],
        'る' => &["ru"],
        'れ' => &["re"],
        'ろ' => &["ro"],
        'わ' | 'ゎ' => &["wa"],
        'ゐ' => &["i", "wi"],
        'ゑ' => &["e", "we"],
        'を' => &["o", "wo"],
        'ん' => &["n", "nn", "m"],
        'ゔ' => &["vu", "bu"],
        _ => &[],
    }
}

/// Readings of two hiragana that form one syllable.
fn digraph(first: char, second: char) -> &'static [&'static str] {
    match (first, second) {
        ('き', 'ゃ') => &["kya"],
        ('き', 'ゅ') => &["kyu"],
        ('き', 'ょ') => &["kyo"],
        ('ぎ', 'ゃ') => &["gya"],
        ('ぎ', 'ゅ') => &["gyu"],
        ('ぎ', 'ょ') => &["gyo"],
        ('し', 'ゃ') => &["sha", "sya"],
        ('し', 'ゅ') => &["shu", "syu"],
        ('し', 'ぇ') => &["she", "sye"],
        ('し', 'ょ') => &["sho", "syo"],
        ('じ' | 'ぢ', 'ゃ') => &["ja", "jya", "zya", "dya"],
        ('じ' | 'ぢ', 'ゅ') => &["ju", "jyu", "zyu", "dyu"],
        ('じ' | 'ぢ', 'ぇ') => &["je", "jye", "zye", "dye"],
        ('じ' | 'ぢ', 'ょ') => &["jo", "jyo", "zyo", "dyo"],
        ('ち', 'ゃ') => &["cha", "tya", "cya"],
        ('ち', 'ゅ') => &["chu", "tyu", "cyu"],
        ('ち', 'ぇ') => &["che", "tye", "cye"],
        ('ち', 'ょ') => &["cho", "tyo", "cyo"],
        ('に', 'ゃ') => &["nya"],
        ('に', 'ゅ') => &["nyu"],
        ('に', 'ょ') => &["nyo"],
        ('ひ', 'ゃ') => &["hya"],
        ('ひ', 'ゅ') => &["hyu"],
        ('ひ', 'ょ') => &["hyo"],
        ('び', 'ゃ') => &["bya"],
        ('び', 'ゅ') => &["byu"],
        ('び', 'ょ') => &["byo"],
        ('ぴ', 'ゃ') => &["pya"],
        ('ぴ', 'ゅ') => &["pyu"],
        ('ぴ', 'ょ') => &["pyo"],
        ('み', 'ゃ') => &["mya"],
        ('み', 'ゅ') => &["myu"],
        ('み', 'ょ') => &["myo"],
        ('り', 'ゃ') => &["rya"],
        ('り', 'ゅ') => &["ryu"],
        ('り', 'ょ') => &["ryo"],
        ('い', 'ぇ') => &["ye"],
        ('う', 'ぃ') => &["wi"],
        ('う', 'ぇ') => &["we"],
        ('う', 'ぉ') => &["wo"],
        ('く', 'ぁ') => &["kwa", "qa"],
        ('く', 'ぃ') => &["kwi", "qi"],
        ('く', 'ぇ') => &["kwe", "qe"],
        ('く', 'ぉ') => &["kwo", "qo"],
        ('ぐ', 'ぁ') => &["gwa"],
        ('す', 'ぃ') => &["si"],
        ('ず', 'ぃ') => &["zi"],
        ('つ', 'ぁ') => &["tsa"],
        ('つ', 'ぃ') => &["tsi"],
        ('つ', 'ぇ') => &["tse"],
        ('つ', 'ぉ') => &["tso"],
        ('て', 'ぃ') => &["ti", "thi"],
        ('て', 'ゅ') => &["tyu", "thu"],
        ('で', 'ぃ') => &["di", "dhi"],
        ('で', 'ゅ') => &["dyu", "dhu"],
        ('と', 'ぅ') => &["tu", "twu"],
        ('ど', 'ぅ') => &["du", "dwu"],
        ('ふ', 'ぁ') => &["fa"],
        ('ふ', 'ぃ') => &["fi"],
        ('ふ', 'ぇ') => &["fe"],
        ('ふ', 'ぉ') => &["fo"],
        ('ふ', 'ゅ') => &["fyu"],
        ('ゔ', 'ぁ') => &["va", "ba"],
        ('ゔ', 'ぃ') => &["vi", "bi"],
        ('ゔ', 'ぇ') => &["ve", "be"],
        ('ゔ', 'ぉ') => &["vo", "bo"],
        ('ゔ', 'ゅ') => &["vyu", "byu"],
        _ => &[],
    }
}
