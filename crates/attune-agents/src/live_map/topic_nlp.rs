//! Topic phrases for a live meeting, from the words alone: no model, no
//! network, about a tenth of a millisecond per passage. It reads English and
//! Danish.
//!
//! A [`TopicNlpIndex`] holds the passages of each topic so far (never ahead
//! of the passage being asked about) and answers four questions:
//!
//! - [`TopicNlpIndex::phrase_group`]: the few phrases that say what one topic
//!   is about, with words every topic shares ranked down;
//! - [`TopicNlpIndex::passage_keyphrases`]: the same for one new passage;
//! - [`TopicNlpIndex::lexical_similarity`] and [`TopicNlpIndex::novelty`]: how
//!   much of a new passage the topic already covers;
//! - [`TopicNlpIndex::name_candidates`]: titles a model can pick from.
//!
//! The method is a port of the prototype measured in the Live Map topic
//! study: content words (stop lists for both languages, procedural words
//! for Danish parliament), runs of one to three of them as candidate
//! phrases, a light suffix stemmer that folds inflections together, TextRank
//! over the topic's words, and a contrast against the other topics. The
//! stemmer is deliberately small (the study found the Snowball stemmers no
//! better on these meetings), so the module needs no crate.
//!
//! Used by [`super::decision::Mapper`] to build topic choices, novelty cues
//! and naming candidates for the live decision model.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use attune_core::language::Language;

/// A topic's number in the index; the caller chooses them.
pub type TopicKey = u32;

const EN_STOP: &str = "
    a about above across actually after again against ago ah all almost alone along already
    also although always am among an and another any anybody anyone anything anyway anywhere
    are arent around as ask asked asking at away back basically be became because become
    becomes been before began begin behind being believe below beside best better between
    big bit both bring brought but by call called came can cannot cant cause certain
    certainly come comes coming could couldnt course currently day definitely did didnt
    different do does doesnt doing done dont down during each early eh either else end
    enough etc even ever every everybody everyone everything everywhere exactly example
    except fact far feel feels few figure find fine first five for found four from full
    further gave get gets getting give given gives go goes going gone gonna good got gotta
    great guess guy guys had hadnt half happen happened happens hard has hasnt have havent
    having he hed hell help her here hers herself hes hey hi him himself his hmm hold home
    hope hour how however huh i id ie if ill im important in indeed instead into is isnt it
    itd itll its itself ive just keep keeps kept kind kinda know known knows last late later
    least leave left less let lets like likely little long look looked looking looks lot
    lots made make makes making many matter may maybe me mean means meant might mind mine
    minute minutes miss mm mmm mm-hmm moment more most mostly move much must my myself name
    near nearly need needed needs neither never new next nice nine no nobody non none nope
    nor not nothing now number obviously of off often oh ok okay old on once one ones only
    onto open or order other others otherwise our ours ourselves out outside over own part
    particular particularly past people perhaps person place plan play please point possible
    pretty probably problem put putting question questions quite rather really reason right
    said same say saying says second see seem seemed seems seen self send sense sent set
    seven several shall she shed shell shes should shouldnt show showed shown shows side
    simply since six small so some somebody someone something sometimes somewhat somewhere
    soon sorry sort sorta sound sounds speak start started starting state still stop stuff
    such suppose sure system take taken takes taking talk talking tell tells ten thank
    thanks that thatd thatll thats the their theirs them themselves then there theres these
    they theyd theyll theyre theyve thing things think thinking thinks third thirty this
    those though thought three through time times to today together told too took top
    totally toward towards tried tries true try trying turn twenty two uh uh-huh um under
    understand unless until up upon us use used uses using usually very via wait want wanted
    wants was wasnt way ways we wed week well went were werent weve what whatever whats when
    where whereas whether which while who whoa whole whom whose why will with within without
    wont word words work worked working works would wouldnt wow yeah yep yes yet you youd
    youll your youre yours yourself yourselves youve deal dealing draw drawing draws drew
    press wipe sit likes ready notice notices specific general meaning basically obviously
    literally honestly actually totally
";

const DA_STOP: &str = "
    af aldrig alle allerede altså alt altid anden andet andre at bag bare bede beder bedst
    bedste begynde begynder begge bekostning blev blive bliver blevet bl.a bl a blot bør
    børn burde bruger brugte både da dag dage dagene dagen debat debatten de del dele delen
    dem den denne dens der derefter deres derfor deri dermed derudover derved det dette dig
    din dine dit dog du efter egen eget egne eks eller ellers en end endda endelig endnu ene
    eneste enhver enten er et faktisk fandt f.eks feks fem find finde finder findes fint
    flere flest flertallet for fordi foregår forhåbentlig forhold forholdsvis forkert forløb
    forslag forslaget fortsat fra frem fremfor fremtid fremtiden fri fru få får fået før
    først første gang gange ganske gavn gerne gider gik giv give giver givet gjort glad god
    gode godt grad grund gøre gør gjorde ham han hans har havde have hel hele heller helt
    hen hende hendes her heraf herfra heri herinde hermed herunder hinanden hvad hvem hver
    hvert hvilke hvilken hvilket hvis hvor hvordan hvorfor hvorimod hvornår hvorvidt hun høj
    høje højere højt i ikke imellem imod ind inden indtil ingen ingenting intet især ja
    jamen jeg jer jeres jo kan kender klar klare klart kom komme kommer kommet kort korte
    kun kunne køre kører kørte lad lade lader lagt lang lange langt lav lave laver lavet
    lidt lige ligesom ligetil lille lykkes lægge lægger længe læse læser løbet man mange med
    meget mellem men mene mener mente mere mest mig min mine mindre mindst mit mod mon mulig
    muligt mulighed muligheder muligheden må måde måske måtte naturligvis ned nej nemlig
    netop ni noget nogen nogle nok nu ny nye nyt når næste næsten nævnt nævnte og også okay
    om omkring omhandler op oppe os over overfor par part parti partier partierne pege peger
    plads pludselig praktisk præcis punkt på ret rigtig rigtigt rimelig rimeligt rund rundt
    sagde sagt samme sammen samtidig se ser set selvfølgelig selv selve sgu sidde sidder
    side sidst sidste sige siger sikker sikkert simpelthen sin sine sit skal ske sker sket
    skridt skulle slags slut sluttet små som stadig start sted steder stede stille stiller
    stod stor store stort straks stå står stærk stærkt styrke styrker støtte støtter støttet
    synes syntes så sådan såfremt således såvel tage tager taget tak tale taler talte tænke
    tænker tænkte tilbage til ting tings to tror troede tusind tydelig tydeligt tæt ud uden
    udfordring udfordringer udover under undgår ved vel velkommen vente venter vi vil ville
    virkelig virkeligheden virke virker vis vise viser visse vist vor vores være været
    værsgo øh øhm æh år årevis års begrænse begrænser bekymrede bekymret bekymring spørgsmål
    spørgsmålet udbredt opmærksomhedspunkter gruppe hovedet virkelighed hensigt hensigten
    intention intentionen
";

const PROCEDURAL_STOP: &str = "
    formand formanden ordfører ordføreren ordførerrækken spørgeren talerstolen bemærkning
    bemærkninger lovforslag lovforslaget forhandlingen forhandling værsgo velkommen tusind
    hr fru medlem minister ministeren salen huset
";

const WEAK_UNIGRAM: &str = "
    able agree agreed bad big clear close come coming detailed different early extra fat
    friendly functional full good great happen hard high huge important individual
    international large late little long low main major multi nice normal obvious old open
    original real right same short simple small special specific strong sure technical
    traditional trendy true unlimited whole wrong young role roles point points idea ideas
    design things stuff bedre brugelig dårlig egen eget enkel enkelt fast fin godt god grøn
    grønne grønt klar klare langsigtede lille lidt mere ny nye privat private reel reelt
    rigtig rimelig forkert stor store små bred brede svær svært nem nemt nemmere lettere
    praktiske eventuelle fælles enkelte samlede ansvar krav orden balance udvikling
    muligheder rettigheder rammer regler forhindringer løsninger
";

const BAD_TRAILING: &str = "
    able bad big clear different detailed early friendly functional good great hard high
    huge important individual international large little long low main major nice obvious
    old original real right same short simple small special specific strong sure technical
    traditional trendy true unlimited whole wrong young bedre dårlig enkel fast fin god grøn
    grønne klar lille ny nye privat private reel rigtig rimelig forkert stor store små svær
    nem praktiske eventuelle fælles enkelte samlede
";

fn word_set(list: &'static str) -> BTreeSet<&'static str> {
    list.split_whitespace().collect()
}

/// Words that say nothing about a topic: both languages' function words and
/// chatter, and the words of a parliamentary chair.
fn stop_words() -> &'static BTreeSet<&'static str> {
    static SET: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        let mut set = word_set(EN_STOP);
        set.extend(word_set(DA_STOP));
        set.extend(word_set(PROCEDURAL_STOP));
        set
    })
}

/// Weak words: fine inside a phrase ("functional design"), never a topic's
/// label alone.
fn weak_unigrams() -> &'static BTreeSet<&'static str> {
    static SET: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| word_set(WEAK_UNIGRAM))
}

/// Words a phrase must not end on.
fn bad_trailing() -> &'static BTreeSet<&'static str> {
    static SET: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| word_set(BAD_TRAILING))
}

/// Chatter that would make a poor title.
const NAME_NOISE: &str = "\
    mainly basically actually really probably generally specifically justify suggestions alright \
    forvejen bekræfte brager undrer deler ambition hovedet virkeligheden forventer arbejder";

fn name_noise() -> &'static BTreeSet<&'static str> {
    static SET: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| word_set(NAME_NOISE))
}

const ACRONYMS: [&str; 8] = ["eu", "tv", "uk", "ev", "id", "ui", "pm", "ai"];
const ABBREVIATIONS: [&str; 7] = ["f.eks.", "bl.a.", "dvs.", "mv.", "e.g.", "i.e.", "etc."];

/// A letter or digit of the languages the module reads.
fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || ('\u{c0}'..='\u{d6}').contains(&c)
        || ('\u{d8}'..='\u{f6}').contains(&c)
        || ('\u{f8}'..='\u{ff}').contains(&c)
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// True when the word has capitals and no lower case: "AI", "EU".
fn all_caps(word: &str) -> bool {
    word.chars().any(char::is_uppercase) && !word.chars().any(char::is_lowercase)
}

fn char_len(word: &str) -> usize {
    word.chars().count()
}

/// Folds an inflected word to a stem: "ladepunkterne" and "ladepunktet" both
/// become "ladepunkt"; "designs" and "designed" become "design". The word is
/// lower case.
pub fn light_stem(word: &str, language: Language) -> String {
    let len = char_len(word);
    if len <= 3 {
        return word.to_owned();
    }
    match language {
        Language::Danish => {
            const SUFFIXES: [&str; 20] = [
                "elserne", "hederne", "ningerne", "erne", "ene", "else", "ende", "hed", "ning",
                "eret", "ede", "ers", "ens", "ets", "en", "et", "er", "es", "e", "s",
            ];
            for suffix in SUFFIXES {
                if len > char_len(suffix) + 3
                    && let Some(base) = word.strip_suffix(suffix)
                {
                    return base.to_owned();
                }
            }
            word.to_owned()
        }
        Language::English => {
            const SUFFIXES: [&str; 25] = [
                "ational", "ization", "fulness", "ousness", "iveness", "tional", "ments", "ings",
                "tion", "sion", "ment", "ness", "able", "ible", "ical", "ally", "ity", "ies",
                "ing", "ers", "ed", "es", "ly", "er", "s",
            ];
            for suffix in SUFFIXES {
                if len > char_len(suffix) + 2
                    && let Some(base) = word.strip_suffix(suffix)
                {
                    return if suffix == "ies" {
                        format!("{base}y")
                    } else {
                        base.to_owned()
                    };
                }
            }
            word.to_owned()
        }
    }
}

/// One word of a passage: as written, and lower case.
struct Token {
    raw: String,
    low: String,
}

/// Blanks "f.eks.", "bl.a.", "e.g." and the like, so their dots do not end a
/// sentence or leave a stray letter.
fn blank_abbreviations(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let at_boundary = i == 0 || !is_word_char(chars[i - 1]);
        if at_boundary {
            let hit = ABBREVIATIONS.iter().find(|abbr| {
                let abbr: Vec<char> = abbr.chars().collect();
                lower[i..].starts_with(&abbr)
            });
            if let Some(abbr) = hit {
                out.push(' ');
                i += abbr.chars().count();
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// The words of a sentence or clause: letters and digits, joined by a hyphen
/// or an apostrophe.
fn tokenize(text: &str) -> Vec<Token> {
    let cleaned = blank_abbreviations(text);
    let chars: Vec<char> = cleaned.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !is_token_char(chars[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() {
            if is_token_char(chars[i]) {
                i += 1;
            } else if (chars[i] == '-' || chars[i] == '\'')
                && chars.get(i + 1).is_some_and(|c| is_token_char(*c))
            {
                i += 2;
            } else {
                break;
            }
        }
        let raw: String = chars[start..i].iter().collect();
        let low = raw.to_lowercase();
        tokens.push(Token { raw, low });
    }
    tokens
}

/// A word that can be part of a topic phrase: not short, not a number, not a
/// stop word.
fn is_content_word(low: &str) -> bool {
    if char_len(low) <= 2 {
        return ACRONYMS.contains(&low);
    }
    if low.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    if stop_words().contains(low) {
        return false;
    }
    if let Some((base, _)) = low.split_once('\'')
        && (stop_words().contains(base) || char_len(base) <= 2)
    {
        return false;
    }
    true
}

/// The sentences of a passage, split after `.`, `?` or `!` and the space.
fn split_sentences(text: &str) -> Vec<String> {
    let text = text.trim();
    let mut sentences = Vec::new();
    let mut current = String::new();
    let mut previous = ' ';
    for c in text.chars() {
        if c.is_whitespace() && matches!(previous, '.' | '?' | '!') {
            let sentence = current.trim();
            if !sentence.is_empty() {
                sentences.push(sentence.to_owned());
            }
            current.clear();
        } else if !(c.is_whitespace() && current.is_empty()) {
            current.push(c);
        }
        previous = c;
    }
    let sentence = current.trim();
    if !sentence.is_empty() {
        sentences.push(sentence.to_owned());
    }
    sentences
}

fn is_clause_break(c: char) -> bool {
    matches!(c, ',' | ';' | ':' | '(' | ')' | '–' | '—' | '"' | '“' | '”')
}

/// A phrase found in a passage.
struct Candidate {
    surface: String,
    /// The words' stems, joined: the key that folds inflections together.
    stem_key: String,
    sentence: usize,
    capitalized: bool,
}

struct RunWord {
    raw: String,
    low: String,
    capitalized: bool,
}

/// Every run of one to three content words in a passage that can stand as a
/// topic phrase.
fn candidate_phrases(text: &str, language: Language) -> Vec<Candidate> {
    let mut out = Vec::new();
    for (sentence_index, sentence) in split_sentences(text).iter().enumerate() {
        for clause in sentence.split(is_clause_break) {
            let mut run: Vec<RunWord> = Vec::new();
            for (index, token) in tokenize(clause).into_iter().enumerate() {
                if is_content_word(&token.low) {
                    let capitalized = (index > 0
                        && token.raw.chars().next().is_some_and(char::is_uppercase))
                        || (all_caps(&token.raw) && char_len(&token.raw) >= 2);
                    run.push(RunWord {
                        raw: token.raw,
                        low: token.low,
                        capitalized,
                    });
                } else if !run.is_empty() {
                    emit_run(&run, sentence_index, language, &mut out);
                    run.clear();
                }
            }
            if !run.is_empty() {
                emit_run(&run, sentence_index, language, &mut out);
            }
        }
    }
    out
}

const MAX_WORDS: usize = 3;

fn emit_run(run: &[RunWord], sentence: usize, language: Language, out: &mut Vec<Candidate>) {
    for start in 0..run.len() {
        for words in 1..=MAX_WORDS.min(run.len() - start) {
            let span = &run[start..start + words];
            let last = &span[words - 1];
            if words == 1 {
                if weak_unigrams().contains(last.low.as_str()) {
                    continue;
                }
                if char_len(&last.low) <= 3 && !all_caps(&last.raw) {
                    continue;
                }
            } else if bad_trailing().contains(last.low.as_str()) {
                continue;
            }
            let mut surfaces = Vec::with_capacity(words);
            let mut stems = Vec::with_capacity(words);
            let mut any_capital = false;
            for word in span {
                if (all_caps(&word.raw) && char_len(&word.raw) >= 2) || word.capitalized {
                    surfaces.push(word.raw.clone());
                    any_capital = true;
                } else {
                    surfaces.push(word.low.clone());
                }
                stems.push(light_stem(&word.low, language));
            }
            out.push(Candidate {
                surface: surfaces.join(" "),
                stem_key: stems.join(" "),
                sentence,
                capitalized: any_capital,
            });
        }
    }
}

/// The stems of a text's content words, in order.
fn content_stems(text: &str, language: Language) -> Vec<String> {
    tokenize(text)
        .into_iter()
        .filter(|t| is_content_word(&t.low))
        .map(|t| light_stem(&t.low, language))
        .collect()
}

/// TextRank over the stems of a topic's passages (a window of four words,
/// damping 0.85, twelve rounds), scaled so the best word scores 1.
fn textrank(passages: &[&str], language: Language) -> BTreeMap<String, f64> {
    const WINDOW: usize = 4;
    const DAMPING: f64 = 0.85;
    const ROUNDS: usize = 12;
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    let mut sequences: Vec<Vec<usize>> = Vec::new();
    for text in passages {
        let mut sequence = Vec::new();
        for stem in content_stems(text, language) {
            let next = index.len();
            sequence.push(*index.entry(stem).or_insert(next));
        }
        sequences.push(sequence);
    }
    if index.is_empty() {
        return BTreeMap::new();
    }
    let n = index.len();
    let mut edges: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); n];
    for sequence in &sequences {
        for (i, &u) in sequence.iter().enumerate() {
            for &v in &sequence[i + 1..sequence.len().min(i + WINDOW)] {
                if u != v {
                    *edges[u].entry(v).or_insert(0.0) += 1.0;
                    *edges[v].entry(u).or_insert(0.0) += 1.0;
                }
            }
        }
    }
    let out_sums: Vec<f64> = edges.iter().map(|e| e.values().sum()).collect();
    let mut scores = vec![1.0; n];
    for _ in 0..ROUNDS {
        let mut next = vec![0.0; n];
        for u in 0..n {
            let mut sum = 0.0;
            for (&v, &weight) in &edges[u] {
                if out_sums[v] > 0.0 {
                    sum += weight / out_sums[v] * scores[v];
                }
            }
            next[u] = (1.0 - DAMPING) + DAMPING * sum;
        }
        scores = next;
    }
    let best = scores.iter().copied().fold(f64::MIN, f64::max);
    index
        .into_iter()
        .map(|(stem, i)| (stem, scores[i] / best))
        .collect()
}

/// One passage of a topic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexedPassage {
    /// How the passage is cited to the model ("P12").
    pub alias: String,
    pub speaker: String,
    pub text: String,
}

/// What one topic has said with one phrase.
#[derive(Default)]
struct PhraseStats {
    count: u32,
    /// In how many of the topic's passages the phrase occurs.
    passages: u32,
    last_passage: Option<usize>,
    speakers: BTreeSet<String>,
    first_passage: usize,
    capitalized: bool,
    /// The ways it was written, with counts, the first written first.
    surfaces: Vec<(String, u32)>,
}

impl PhraseStats {
    /// The way the phrase was most often written; the first of equals.
    fn surface(&self) -> &str {
        let mut best: Option<&(String, u32)> = None;
        for entry in &self.surfaces {
            if best.is_none_or(|b| entry.1 > b.1) {
                best = Some(entry);
            }
        }
        best.map_or("", |(surface, _)| surface.as_str())
    }
}

#[derive(Default)]
struct TopicData {
    passages: Vec<IndexedPassage>,
    phrases: BTreeMap<String, PhraseStats>,
    /// The topic's content-word stems with their counts.
    stems: BTreeMap<String, u32>,
}

/// How much of a passage a topic has not said before.
#[derive(Clone, Debug, PartialEq)]
pub struct Novelty {
    /// The share of the passage's content-word stems the topic has not used,
    /// to two places.
    pub ratio: f64,
    /// Up to four of the passage's phrases that bring such a word.
    pub phrases: Vec<String>,
    /// Cosine similarity of the passage and the topic, to two places.
    pub similarity: f64,
}

/// Minimum unique content stems for a passage to count toward meeting-wide
/// background term frequencies (keeps short backchannels and handoffs out).
const BACKGROUND_MIN_STEMS: usize = 10;
/// Minimum substantive passages before meeting-wide background suppression
/// engages.
const BACKGROUND_MIN_PASSAGES: u32 = 3;
/// A stem or phrase occurring in more than this share of the meeting's
/// substantive passages is down-weighted as meeting-wide background.
const BACKGROUND_SHARE: f64 = 0.40;

/// The topics of a meeting so far, each with its passages and phrases.
pub struct TopicNlpIndex {
    language: Language,
    agenda_stems: BTreeSet<String>,
    topics: BTreeMap<TopicKey, TopicData>,
    /// Each phrase's topics.
    phrase_topics: BTreeMap<String, BTreeSet<TopicKey>>,
    /// In how many passages, of any topic, each phrase occurs.
    phrase_passages: BTreeMap<String, u32>,
    /// Substantive passages (`>= BACKGROUND_MIN_STEMS` unique content stems)
    /// seen across the meeting so far, regardless of topic.
    meeting_passages: u32,
    /// In how many substantive passages across the meeting each content stem
    /// occurs.
    stem_passages: BTreeMap<String, u32>,
    /// In how many substantive passages across the meeting each candidate
    /// phrase occurs.
    substantive_phrase_passages: BTreeMap<String, u32>,
}

impl TopicNlpIndex {
    /// An empty index. The agenda's words rank a little higher in a phrase.
    pub fn new(language: Language, agenda: &[&str]) -> Self {
        let mut agenda_stems = BTreeSet::new();
        for item in agenda {
            agenda_stems.extend(content_stems(item, language));
        }
        Self {
            language,
            agenda_stems,
            topics: BTreeMap::new(),
            phrase_topics: BTreeMap::new(),
            phrase_passages: BTreeMap::new(),
            meeting_passages: 0,
            stem_passages: BTreeMap::new(),
            substantive_phrase_passages: BTreeMap::new(),
        }
    }

    /// Share of the meeting's substantive passages so far that contain `stem`,
    /// or `0.0` before `BACKGROUND_MIN_PASSAGES` substantive passages exist.
    fn stem_background_share(&self, stem: &str) -> f64 {
        if self.meeting_passages < BACKGROUND_MIN_PASSAGES {
            return 0.0;
        }
        f64::from(self.stem_passages.get(stem).copied().unwrap_or(0))
            / f64::from(self.meeting_passages)
    }

    /// True when `stem` occurs across more than `BACKGROUND_SHARE` of the
    /// meeting's substantive passages so far.
    fn is_background_stem(&self, stem: &str) -> bool {
        self.stem_background_share(stem) > BACKGROUND_SHARE
    }

    /// Meeting-wide specificity factor (`0.01..=1.0`): suppresses terms and
    /// phrases frequent across most of the meeting's substantive passages so
    /// a single-topic index does not latch onto domain-wide nouns.
    fn background_factor(&self, stem_key: &str, stems: &[&str]) -> f64 {
        if self.meeting_passages < BACKGROUND_MIN_PASSAGES || stems.is_empty() {
            return 1.0;
        }
        let damp = |share: f64| -> f64 {
            if share > BACKGROUND_SHARE {
                ((1.0 - share).max(0.05) / (1.0 - BACKGROUND_SHARE)).powi(2)
            } else {
                1.0
            }
        };
        if stems.len() == 1 {
            return damp(self.stem_background_share(stems[0]));
        }
        let phrase_share = f64::from(
            self.substantive_phrase_passages
                .get(stem_key)
                .copied()
                .unwrap_or(0),
        ) / f64::from(self.meeting_passages);
        let by_phrase = damp(phrase_share);
        let stem_mean = stems
            .iter()
            .map(|s| damp(self.stem_background_share(s)))
            .sum::<f64>()
            / stems.len() as f64;
        by_phrase.min(stem_mean)
    }

    pub fn language(&self) -> Language {
        self.language
    }

    /// The topic's passages, oldest first.
    pub fn passages(&self, topic: TopicKey) -> &[IndexedPassage] {
        self.topics
            .get(&topic)
            .map_or(&[], |data| data.passages.as_slice())
    }

    /// Adds a passage to a topic, making the topic if it is new.
    pub fn add_passage(&mut self, topic: TopicKey, alias: &str, speaker: &str, text: &str) {
        let language = self.language;
        let data = self.topics.entry(topic).or_default();
        let ordinal = data.passages.len();
        data.passages.push(IndexedPassage {
            alias: alias.to_owned(),
            speaker: speaker.to_owned(),
            text: text.to_owned(),
        });
        let stems = content_stems(text, language);
        let mut unique_stems: BTreeSet<String> = BTreeSet::new();
        for stem in stems {
            *data.stems.entry(stem.clone()).or_insert(0) += 1;
            unique_stems.insert(stem);
        }
        let substantive = unique_stems.len() >= BACKGROUND_MIN_STEMS;
        if substantive {
            self.meeting_passages += 1;
            for stem in unique_stems {
                *self.stem_passages.entry(stem).or_insert(0) += 1;
            }
        }
        let mut seen = BTreeSet::new();
        for candidate in candidate_phrases(text, language) {
            let stats = data.phrases.entry(candidate.stem_key.clone()).or_default();
            if stats.count == 0 {
                stats.first_passage = ordinal;
            }
            stats.count += 1;
            if stats.last_passage != Some(ordinal) {
                stats.passages += 1;
                stats.last_passage = Some(ordinal);
            }
            match stats
                .surfaces
                .iter_mut()
                .find(|(surface, _)| *surface == candidate.surface)
            {
                Some(entry) => entry.1 += 1,
                None => stats.surfaces.push((candidate.surface.clone(), 1)),
            }
            stats.speakers.insert(speaker.to_owned());
            stats.capitalized |= candidate.capitalized;
            self.phrase_topics
                .entry(candidate.stem_key.clone())
                .or_default()
                .insert(topic);
            if seen.insert(candidate.stem_key.clone()) {
                *self
                    .phrase_passages
                    .entry(candidate.stem_key.clone())
                    .or_insert(0) += 1;
                if substantive {
                    *self
                        .substantive_phrase_passages
                        .entry(candidate.stem_key)
                        .or_insert(0) += 1;
                }
            }
        }
    }

    /// The topic's best `k` phrases with their scores, best first, none
    /// sharing words with a better one: phrases the topic says more often
    /// than the other topics, in more of its passages and by more of its
    /// speakers, two- and three-word phrases and long Danish compounds
    /// ahead of single words.
    pub fn phrase_group(&self, topic: TopicKey, k: usize) -> Vec<(String, f64)> {
        let Some(data) = self.topics.get(&topic) else {
            return Vec::new();
        };
        if data.phrases.is_empty() {
            return Vec::new();
        }
        let passages: Vec<&str> = data.passages.iter().map(|p| p.text.as_str()).collect();
        let rank = textrank(&passages, self.language);
        let topic_count = self.topics.len().max(1) as f64;
        let passage_count = passages.len().max(1);

        struct Scored<'a> {
            surface: &'a str,
            stem_key: &'a str,
            score: f64,
        }
        let mut scored: Vec<Scored> = Vec::with_capacity(data.phrases.len());
        for (stem_key, stats) in &data.phrases {
            let stems: Vec<&str> = stem_key.split(' ').collect();
            let words = stems.len();
            let surface = stats.surface();
            let tf = f64::from(stats.count);
            let df = self.phrase_topics.get(stem_key).map_or(0, BTreeSet::len);
            let outside: u32 = self
                .topics
                .iter()
                .filter(|(other, _)| **other != topic)
                .filter_map(|(_, other)| other.phrases.get(stem_key))
                .map(|s| s.count)
                .sum();
            let idf = (1.0 + topic_count / df.max(1) as f64).ln() + 0.25;
            // Without a second topic, `outside` is always zero; do not let
            // linear `tf` boost single repeated domain nouns over phrases.
            let contrast = if self.topics.len() <= 1 {
                1.0
            } else {
                (tf + 0.4) / (1.0 + 1.8 * f64::from(outside))
            };
            let bg = self.background_factor(stem_key, &stems);
            let rank_score = stems
                .iter()
                .map(|s| {
                    let base = rank.get(*s).copied().unwrap_or(0.2);
                    if self.is_background_stem(s) {
                        base * 0.15
                    } else {
                        base
                    }
                })
                .sum::<f64>()
                / words as f64;
            let first = if stats.passages > 0 {
                stats.first_passage
            } else {
                passage_count
            };
            let position = 1.0 + 0.30 / (1.0 + 0.25 * first as f64);
            let spread = 1.0 + 0.25 * f64::from(stats.passages).ln_1p();
            let speakers = 1.0 + 0.35 * stats.speakers.len().saturating_sub(1) as f64;
            let danish = self.language == Language::Danish;
            let surface_len = char_len(surface);
            let shape = if words == 2 {
                2.1
            } else if words == 3 {
                1.85
            } else if danish && surface_len >= 11 {
                1.95
            } else if danish && surface_len >= 8 {
                1.45
            } else {
                0.85
            };
            let capital = if stats.capitalized { 1.05 } else { 1.0 };
            let agenda = if stems.iter().any(|s| self.agenda_stems.contains(*s)) {
                1.20
            } else {
                1.0
            };
            let score = tf.ln_1p()
                * idf
                * (0.35 + contrast)
                * (0.45 + rank_score)
                * position
                * spread
                * speakers
                * shape
                * capital
                * agenda
                * bg;
            scored.push(Scored {
                surface,
                stem_key,
                score,
            });
        }
        scored.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.surface.cmp(b.surface))
                .then_with(|| a.stem_key.cmp(b.stem_key))
        });

        let mut kept: Vec<(String, f64)> = Vec::new();
        let mut kept_stems: Vec<BTreeSet<&str>> = Vec::new();
        for item in &scored {
            let set: BTreeSet<&str> = item.stem_key.split(' ').collect();
            let overlaps = kept_stems.iter().any(|other| {
                set.is_subset(other)
                    || other.is_subset(&set)
                    || set.intersection(other).count() >= 2
            });
            if !overlaps {
                kept.push((item.surface.to_owned(), item.score));
                kept_stems.push(set);
            }
            if kept.len() >= k {
                break;
            }
        }
        kept
    }

    /// The best `k` phrases of one passage, best first.
    pub fn passage_keyphrases(&self, text: &str, k: usize) -> Vec<String> {
        let candidates = candidate_phrases(text, self.language);
        if candidates.is_empty() {
            return Vec::new();
        }
        struct Found {
            count: u32,
            first_sentence: usize,
            surfaces: Vec<(String, u32)>,
        }
        let mut found: BTreeMap<&str, Found> = BTreeMap::new();
        for candidate in &candidates {
            let entry = found.entry(candidate.stem_key.as_str()).or_insert(Found {
                count: 0,
                first_sentence: candidate.sentence,
                surfaces: Vec::new(),
            });
            entry.count += 1;
            match entry
                .surfaces
                .iter_mut()
                .find(|(surface, _)| *surface == candidate.surface)
            {
                Some(surface) => surface.1 += 1,
                None => entry.surfaces.push((candidate.surface.clone(), 1)),
            }
        }
        let danish = self.language == Language::Danish;
        let mut scored: Vec<(String, &str, f64)> = Vec::new();
        for (stem_key, entry) in &found {
            let mut surface = "";
            let mut best = 0;
            for (candidate_surface, count) in &entry.surfaces {
                if *count > best {
                    best = *count;
                    surface = candidate_surface;
                }
            }
            let stems: Vec<&str> = stem_key.split(' ').collect();
            let words = stems.len();
            let shape = if words == 2 {
                2.0
            } else if words == 3 {
                1.75
            } else if danish && char_len(surface) >= 10 {
                1.85
            } else {
                0.85
            };
            let position = 1.0 + 0.25 / (1.0 + entry.first_sentence as f64);
            let elsewhere = self.phrase_passages.get(*stem_key).copied().unwrap_or(0);
            let idf = 1.0 / (2.0 + f64::from(elsewhere)).log2();
            let bg = self.background_factor(stem_key, &stems);
            let score = f64::from(entry.count).ln_1p() * shape * position * (0.4 + idf) * bg;
            scored.push((surface.to_owned(), stem_key, score));
        }
        scored.sort_by(|a, b| {
            b.2.total_cmp(&a.2)
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.cmp(b.1))
        });
        let mut kept: Vec<String> = Vec::new();
        let mut kept_stems: Vec<BTreeSet<&str>> = Vec::new();
        for (surface, stem_key, _) in &scored {
            let set: BTreeSet<&str> = stem_key.split(' ').collect();
            if kept_stems
                .iter()
                .any(|other| set.is_subset(other) || other.is_subset(&set))
            {
                continue;
            }
            kept.push(surface.clone());
            kept_stems.push(set);
            if kept.len() >= k {
                break;
            }
        }
        kept
    }

    /// Cosine similarity of a passage and a topic over their content-word
    /// stems, 0 to 1; a stem found in few topics counts for more.
    pub fn lexical_similarity(&self, text: &str, topic: TopicKey) -> f64 {
        let Some(data) = self.topics.get(&topic) else {
            return 0.0;
        };
        let mut passage: BTreeMap<String, u32> = BTreeMap::new();
        for stem in content_stems(text, self.language) {
            *passage.entry(stem).or_insert(0) += 1;
        }
        if passage.is_empty() || data.stems.is_empty() {
            return 0.0;
        }
        let topic_count = self.topics.len().max(1) as f64;
        let weight = |stem: &str, count: u32| {
            let df = self
                .topics
                .values()
                .filter(|t| t.phrases.get(stem).is_some_and(|s| s.count > 0))
                .count();
            let idf = (1.0 + topic_count / df.max(1) as f64).ln() + 0.5;
            let bg = if self.is_background_stem(stem) {
                0.15
            } else {
                1.0
            };
            (1.0 + f64::from(count).ln()) * idf * bg
        };
        let passage_weights: BTreeMap<&str, f64> = passage
            .iter()
            .map(|(stem, count)| (stem.as_str(), weight(stem, *count)))
            .collect();
        let topic_weights: BTreeMap<&str, f64> = data
            .stems
            .iter()
            .map(|(stem, count)| (stem.as_str(), weight(stem, *count)))
            .collect();
        let dot: f64 = passage_weights
            .iter()
            .filter_map(|(stem, w)| topic_weights.get(stem).map(|t| w * t))
            .sum();
        let passage_norm = passage_weights.values().map(|w| w * w).sum::<f64>().sqrt();
        let topic_norm = topic_weights.values().map(|w| w * w).sum::<f64>().sqrt();
        if passage_norm > 0.0 && topic_norm > 0.0 {
            dot / (passage_norm * topic_norm)
        } else {
            0.0
        }
    }

    /// How much of a passage the topic has not said. Without such a topic
    /// the whole passage is new.
    pub fn novelty(&self, text: &str, topic: Option<TopicKey>) -> Novelty {
        let passage: BTreeSet<String> = content_stems(text, self.language).into_iter().collect();
        let data = topic.and_then(|t| self.topics.get(&t));
        let (Some(topic), Some(data)) = (topic, data) else {
            return Novelty {
                ratio: 1.0,
                phrases: self.passage_keyphrases(text, 4),
                similarity: 0.0,
            };
        };
        if passage.is_empty() {
            return Novelty {
                ratio: 1.0,
                phrases: self.passage_keyphrases(text, 4),
                similarity: 0.0,
            };
        }
        // Compare against non-background stems when available so meeting-wide
        // domain nouns do not depress novelty on a distinct new angle.
        let foreground: Vec<&String> = passage
            .iter()
            .filter(|stem| !self.is_background_stem(stem))
            .collect();
        let basis: Vec<&String> = if foreground.is_empty() {
            passage.iter().collect()
        } else {
            foreground
        };
        let unseen = basis
            .iter()
            .filter(|stem| !data.stems.contains_key((*stem).as_str()))
            .count();
        let ratio = unseen as f64 / basis.len().max(1) as f64;
        let phrases = self
            .passage_keyphrases(text, 6)
            .into_iter()
            .filter(|phrase| {
                content_stems(phrase, self.language)
                    .iter()
                    .any(|stem| !self.is_background_stem(stem) && !data.stems.contains_key(stem))
            })
            .take(4)
            .collect();
        Novelty {
            ratio: (ratio * 100.0).round() / 100.0,
            phrases,
            similarity: (self.lexical_similarity(text, topic) * 100.0).round() / 100.0,
        }
    }

    /// The speakers heard on the topic, sorted.
    pub fn speakers(&self, topic: TopicKey) -> Vec<String> {
        let speakers: BTreeSet<&str> = self
            .passages(topic)
            .iter()
            .map(|p| p.speaker.as_str())
            .collect();
        speakers.into_iter().map(str::to_owned).collect()
    }

    /// The topic's latest passage worth showing as where it stands: skips a
    /// chair's short hand-off after a long speech by someone else, and a turn
    /// of a few words. `[P12] Anna: …`, whole.
    pub fn recent_tail(&self, topic: TopicKey) -> Option<String> {
        let passages = self.passages(topic);
        let last = passages.last()?;
        let long: Vec<&IndexedPassage> = passages
            .iter()
            .filter(|p| p.text.split_whitespace().count() >= 60)
            .collect();
        let mut chosen = last;
        let handoff = long
            .last()
            .filter(|l| last.text.split_whitespace().count() < 45 && last.speaker != l.speaker);
        if let Some(long_turn) = handoff {
            chosen = long_turn;
        } else {
            for candidate in passages.iter().rev() {
                let words = candidate.text.split_whitespace().count();
                if words >= 6 && content_stems(&candidate.text, self.language).len() >= 3 {
                    chosen = candidate;
                    break;
                }
            }
        }
        Some(format!(
            "[{}] {}: {}",
            chosen.alias, chosen.speaker, chosen.text
        ))
    }

    /// What opened the topic: its first passage of eight words or more, or
    /// else its first.
    pub fn opening(&self, topic: TopicKey) -> Option<&str> {
        let passages = self.passages(topic);
        let first = passages.first()?;
        let chosen = passages
            .iter()
            .find(|p| p.text.split_whitespace().count() >= 8)
            .unwrap_or(first);
        Some(chosen.text.as_str())
    }

    /// Titles for a topic and its phrase group of five, for a model to pick a
    /// title from. A title pairs substantive phrases ("Remote control &
    /// Battery"), or a name with a subject ("Liberal Alliance: Ejendomsret
    /// & Direktiver"); a name alone is never a title. A topic of eight
    /// passages or more also draws on its first half, so a word of its last
    /// minutes does not push out what it opened with.
    pub fn name_candidates(&self, topic: TopicKey, limit: usize) -> NameCandidates {
        let group = self.phrase_group(topic, 16);
        let passages = self.passages(topic);
        let early = if passages.len() >= 8 {
            let mut early = TopicNlpIndex::new(self.language, &[]);
            for p in &passages[..passages.len() / 2] {
                early.add_passage(0, &p.alias, &p.speaker, &p.text);
            }
            early.phrase_group(0, 6)
        } else {
            Vec::new()
        };

        struct Named {
            title: String,
            stems: BTreeSet<String>,
            entity_only: bool,
        }
        let normalize = |items: &[(String, f64)]| -> Vec<Named> {
            let mut seen = BTreeSet::new();
            let mut out = Vec::new();
            for (phrase, _) in items {
                let cleaned: String = phrase
                    .split_whitespace()
                    .filter(|w| !name_noise().contains(w.to_lowercase().as_str()))
                    .collect::<Vec<_>>()
                    .join(" ");
                if cleaned.is_empty()
                    || char_len(&cleaned) <= 3
                    || name_noise().contains(cleaned.to_lowercase().as_str())
                {
                    continue;
                }
                let stem = cleaned
                    .to_lowercase()
                    .split_whitespace()
                    .map(|w| light_stem(w, self.language))
                    .collect::<Vec<_>>()
                    .join(" ");
                if !seen.insert(stem.clone()) {
                    continue;
                }
                let entity_only = !phrase.is_empty()
                    && phrase
                        .split_whitespace()
                        .all(|w| w.chars().next().is_some_and(char::is_uppercase));
                out.push(Named {
                    title: capitalize_first(&cleaned),
                    stems: stem.split(' ').map(str::to_owned).collect(),
                    entity_only,
                });
            }
            out
        };
        let main = normalize(&group);
        let early = normalize(&early);

        let mut ordered: Vec<&Named> = Vec::new();
        let mut used: Vec<&BTreeSet<String>> = Vec::new();
        // Takes an item unless a better one already holds its words.
        fn add<'a>(
            item: &'a Named,
            ordered: &mut Vec<&'a Named>,
            used: &mut Vec<&'a BTreeSet<String>>,
        ) -> bool {
            if used
                .iter()
                .any(|u| item.stems.is_subset(u) || u.is_subset(&item.stems))
            {
                return false;
            }
            ordered.push(item);
            used.push(&item.stems);
            true
        }
        for item in &early {
            if !item.entity_only
                && (item.title.split_whitespace().count() >= 2 || char_len(&item.title) >= 10)
                && add(item, &mut ordered, &mut used)
            {
                break;
            }
        }
        for item in main.iter().filter(|n| !n.entity_only) {
            add(item, &mut ordered, &mut used);
            if ordered.len() >= 6 {
                break;
            }
        }
        for item in main.iter().filter(|n| n.entity_only) {
            add(item, &mut ordered, &mut used);
            if ordered.len() >= 8 {
                break;
            }
        }
        let phrase_group: Vec<String> = ordered.iter().take(5).map(|n| n.title.clone()).collect();
        let substantive: Vec<&str> = ordered
            .iter()
            .filter(|n| !n.entity_only)
            .map(|n| n.title.as_str())
            .collect();
        let entities: Vec<&str> = ordered
            .iter()
            .filter(|n| n.entity_only)
            .map(|n| n.title.as_str())
            .collect();

        let mut titles: Vec<String> = Vec::new();
        'pairs: for i in 0..substantive.len().min(3) {
            for j in i + 1..substantive.len().min(4) {
                let pair = format!("{} & {}", substantive[i], substantive[j]);
                if !titles.contains(&pair) {
                    titles.push(pair);
                }
                if titles.len() >= 4 {
                    break 'pairs;
                }
            }
        }
        if let (Some(entity), Some(first)) = (entities.first(), substantive.first()) {
            let title = match substantive.get(1) {
                Some(second) => format!("{entity}: {first} & {second}"),
                None => format!("{entity}: {first}"),
            };
            if !titles.contains(&title) {
                titles.push(title);
            }
        }
        for phrase in &substantive {
            if phrase.split_whitespace().count() >= 2 && !titles.iter().any(|t| t == phrase) {
                titles.push((*phrase).to_owned());
            }
            if titles.len() >= limit {
                break;
            }
        }
        if titles.is_empty() {
            titles = main.iter().take(limit).map(|n| n.title.clone()).collect();
        }
        titles.truncate(limit);
        NameCandidates {
            titles,
            phrase_group,
        }
    }
}

/// What [`TopicNlpIndex::name_candidates`] found for a topic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameCandidates {
    /// Titles to choose from, best guess first.
    pub titles: Vec<String>,
    /// The topic's five phrases, the identity the topic keeps beside its
    /// title.
    pub phrase_group: Vec<String>,
}

fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Meeting = &'static [(TopicKey, &'static str, &'static str, &'static str)];

    /// A synthetic English meeting of three topics.
    const EN: Meeting = &[
        (
            1,
            "P1",
            "Anna",
            "So the remote control needs a battery that lasts, and the remote control should be cheap to produce.",
        ),
        (
            1,
            "P2",
            "Ben",
            "The battery could be solar, but a solar cell makes the remote control more expensive.",
        ),
        (
            1,
            "P3",
            "Anna",
            "Okay. Battery life matters more than the solar cell for the user.",
        ),
        (
            2,
            "P4",
            "Cleo",
            "Now the interface design: the buttons, the scroll wheel and the LCD screen layout.",
        ),
        (
            2,
            "P5",
            "Ben",
            "The scroll wheel is a nice design, but the LCD screen costs too much. Buttons are cheaper.",
        ),
        (
            2,
            "P6",
            "Cleo",
            "We could use the buttons for the channel selection and drop the LCD screen.",
        ),
        (
            3,
            "P7",
            "Dan",
            "Finally the marketing budget: advertising on television and the launch event in Berlin.",
        ),
        (
            3,
            "P8",
            "Anna",
            "The launch event in Berlin is expensive; television advertising reaches more customers.",
        ),
    ];

    /// A synthetic Danish meeting of two topics.
    const DA: Meeting = &[
        (
            1,
            "P1",
            "Mette",
            "Formanden: Vi skal drøfte ladepunkterne ved bygninger, og ladepunkterne skal have regler.",
        ),
        (
            1,
            "P2",
            "Jens",
            "Ladepunkterne i boligforeninger er et problem, fordi ejendomsretten er uklar.",
        ),
        (
            1,
            "P3",
            "Mette",
            "Tak. Reglerne for ladepunkterne bør gælde f.eks. i boligforeningerne.",
        ),
        (
            2,
            "P4",
            "Lone",
            "Nu til EU-direktivet om bygningers energimæssige ydeevne og energimærkningen.",
        ),
        (
            2,
            "P5",
            "Jens",
            "Energimærkningen af bygninger er dyr, og direktivet kræver renovering af ejendommene.",
        ),
        (
            2,
            "P6",
            "Lone",
            "Hr. Jens har ret i, at direktivets krav om renovering rammer ejendomsejerne hårdt.",
        ),
    ];

    fn index(language: Language, meeting: Meeting) -> TopicNlpIndex {
        let mut index = TopicNlpIndex::new(language, &[]);
        for (topic, alias, speaker, text) in meeting {
            index.add_passage(*topic, alias, speaker, text);
        }
        index
    }

    fn surfaces(group: &[(String, f64)]) -> Vec<&str> {
        group.iter().map(|(s, _)| s.as_str()).collect()
    }

    // The expected values below come from running the prototype's Python
    // engine on the same text.

    #[test]
    fn english_phrase_groups_name_each_topic() {
        let index = index(Language::English, EN);
        let one = index.phrase_group(1, 5);
        assert_eq!(
            surfaces(&one),
            [
                "remote control",
                "solar cell",
                "battery",
                "life matters",
                "lasts"
            ]
        );
        for (got, want) in one.iter().zip([56.668, 27.926, 21.267, 4.875, 2.35]) {
            assert!((got.1 - want).abs() < 0.002, "{got:?} vs {want}");
        }
        assert_eq!(
            surfaces(&index.phrase_group(2, 5)),
            [
                "LCD screen",
                "scroll wheel",
                "buttons",
                "screen costs",
                "screen layout"
            ]
        );
        assert_eq!(
            surfaces(&index.phrase_group(3, 5)),
            [
                "launch event",
                "television",
                "advertising",
                "Berlin",
                "marketing budget"
            ]
        );
    }

    #[test]
    fn danish_phrase_groups_prefer_long_compounds() {
        let index = index(Language::Danish, DA);
        assert_eq!(
            surfaces(&index.phrase_group(1, 5)),
            [
                "ladepunkterne",
                "boligforeninger",
                "ejendomsretten",
                "boligforeningerne",
                "reglerne"
            ]
        );
        assert_eq!(
            surfaces(&index.phrase_group(2, 5)),
            [
                "energimærkningen",
                "renovering",
                "direktivet",
                "bygningers energimæssige",
                "energimæssige ydeevne"
            ]
        );
    }

    #[test]
    fn a_passage_keyphrases_and_similarity_follow_the_prototype() {
        let en = index(Language::English, EN);
        let battery = "Let us talk about the battery and the solar cell again, and the price of the remote control.";
        assert_eq!(
            en.passage_keyphrases(battery, 5),
            ["remote control", "solar cell", "price", "battery"]
        );
        assert!((en.lexical_similarity(battery, 1) - 0.7837).abs() < 1e-3);
        assert_eq!(en.lexical_similarity(battery, 2), 0.0);
        let ads = "The advertising budget for television is too high for the launch.";
        assert_eq!(
            en.passage_keyphrases(ads, 5),
            ["advertising budget", "launch", "television"]
        );
        assert!((en.lexical_similarity(ads, 3) - 0.6095).abs() < 1e-3);

        let da = index(Language::Danish, DA);
        let charging = "Ladepunkterne i boligforeningerne kræver nye regler om ejendomsretten.";
        assert_eq!(
            da.passage_keyphrases(charging, 5),
            [
                "boligforeningerne kræver",
                "ejendomsretten",
                "ladepunkterne"
            ]
        );
        assert!((da.lexical_similarity(charging, 1) - 0.6992).abs() < 1e-3);
        assert!((da.lexical_similarity(charging, 2) - 0.0971).abs() < 1e-3);
        let energy = "Energimærkningen og direktivet om renovering af bygninger.";
        assert_eq!(
            da.passage_keyphrases(energy, 5),
            ["direktivet", "energimærkningen", "renovering", "bygninger"]
        );
        assert!((da.lexical_similarity(energy, 2) - 0.6936).abs() < 1e-3);
    }

    #[test]
    fn stemmer_folds_inflections() {
        let en = Language::English;
        assert_eq!(light_stem("designs", en), light_stem("designed", en));
        assert_eq!(light_stem("batteries", en), "battery");
        assert_eq!(light_stem("the", en), "the");
        let da = Language::Danish;
        assert_eq!(light_stem("direktivet", da), light_stem("direktiver", da));
        assert_eq!(light_stem("ladepunkterne", da), "ladepunkt");
        assert_eq!(light_stem("hus", da), "hus");
    }

    #[test]
    fn content_words_skip_stop_words_numbers_and_short_words() {
        assert!(!is_content_word("the"));
        assert!(!is_content_word("og"));
        assert!(!is_content_word("2024"));
        assert!(!is_content_word("ab"));
        assert!(is_content_word("eu"));
        assert!(is_content_word("battery"));
        assert!(is_content_word("direktivet"));
    }

    #[test]
    fn abbreviations_are_dropped_from_the_words() {
        let tokens: Vec<String> = tokenize("Det gælder f.eks. boliger, e.g. huse.")
            .into_iter()
            .map(|t| t.low)
            .collect();
        assert_eq!(tokens, ["det", "gælder", "boliger", "huse"]);
        assert_eq!(
            split_sentences("Første sætning. Anden? Tredje!"),
            ["Første sætning.", "Anden?", "Tredje!"]
        );
    }

    #[test]
    fn novelty_says_how_much_is_unsaid() {
        let index = index(Language::English, EN);
        let same = index.novelty("The battery and the solar cell.", Some(1));
        assert_eq!(same.ratio, 0.0);
        assert!(same.phrases.is_empty());
        let other = index.novelty(
            "The warranty covers the plastic casing for two years.",
            Some(1),
        );
        assert_eq!(other.ratio, 1.0);
        assert!(!other.phrases.is_empty() && other.phrases.len() <= 4);
        assert_eq!(other.similarity, 0.0);
        let none = index.novelty("The battery.", None);
        assert_eq!(none.ratio, 1.0);
        assert_eq!(none.similarity, 0.0);
    }

    #[test]
    fn empty_and_unknown_topics_give_nothing() {
        let index = TopicNlpIndex::new(Language::English, &[]);
        assert!(index.phrase_group(1, 5).is_empty());
        assert!(index.passage_keyphrases("", 5).is_empty());
        assert_eq!(index.lexical_similarity("battery", 9), 0.0);
        assert!(index.recent_tail(1).is_none());
        assert!(index.opening(1).is_none());
    }

    #[test]
    fn recent_tail_skips_a_handoff_after_a_long_speech() {
        let mut index = TopicNlpIndex::new(Language::English, &[]);
        let long = "battery ".repeat(70);
        index.add_passage(1, "P1", "Anna", &long);
        index.add_passage(1, "P2", "Chair", "Thank you, next.");
        let tail = index.recent_tail(1).unwrap_or_default();
        assert!(tail.starts_with("[P1] Anna: battery"), "{tail}");

        let mut index = TopicNlpIndex::new(Language::English, &[]);
        index.add_passage(
            1,
            "P1",
            "Anna",
            "The remote control needs a better battery.",
        );
        index.add_passage(1, "P2", "Ben", "Yes.");
        let tail = index.recent_tail(1).unwrap_or_default();
        assert!(tail.starts_with("[P1] Anna:"), "{tail}");
        assert_eq!(
            index.opening(1),
            Some("The remote control needs a better battery.")
        );
        assert_eq!(index.speakers(1), ["Anna", "Ben"]);
    }

    #[test]
    fn name_candidates_pair_phrases_and_keep_the_group() {
        let index = index(Language::English, EN);
        let names = index.name_candidates(1, 6);
        assert_eq!(
            names.titles.first().map(String::as_str),
            Some("Remote control & Solar cell")
        );
        assert!(names.titles.len() <= 6);
        assert_eq!(
            names.phrase_group.first().map(String::as_str),
            Some("Remote control")
        );
        assert!(names.phrase_group.len() <= 5);
        assert!(index.name_candidates(9, 6).titles.is_empty());
    }

    #[test]
    fn results_are_deterministic() {
        let a = index(Language::Danish, DA);
        let b = index(Language::Danish, DA);
        for topic in [1, 2] {
            assert_eq!(a.phrase_group(topic, 16), b.phrase_group(topic, 16));
            assert_eq!(a.name_candidates(topic, 6), b.name_candidates(topic, 6));
        }
    }

    #[test]
    fn single_topic_background_terms_do_not_dominate_phrases_or_novelty() {
        // Four substantive passages in a single topic all share meeting-wide
        // domain nouns ("charger", "vehicle", "station"), while each passage
        // raises its own specific angle. With only one topic in the index,
        // those ubiquitous domain nouns must be treated as background rather
        // than dominating phrase_group or depressing novelty on a new angle.
        let mut index = TopicNlpIndex::new(Language::English, &[]);
        let speeches = [
            (
                "P1",
                "Speaker 1",
                "The vehicle charger station proposal follows European directive standards for residential tenants, cooperative housing boards, apartment leases, and rapid climate transition targets across urban districts.",
            ),
            (
                "P2",
                "Speaker 2",
                "Every vehicle charger station installation affects suburban homeowners, commuter traffic emissions, neighborhood air quality, municipal permitting workflows, and public utility grid planning.",
            ),
            (
                "P3",
                "Speaker 3",
                "This vehicle charger station draft risks excessive regulatory gold-plating, legal disputes between landlords and tenants, mandatory removal expenses, and disproportionate administrative burdens.",
            ),
            (
                "P4",
                "Speaker 4",
                "A vehicle charger station near shared courtyards raises aesthetic guidelines, visual clutter concerns, historic facade preservation, courtyard maintenance obligations, and property boundary rules.",
            ),
        ];
        for (alias, speaker, text) in speeches {
            index.add_passage(1, alias, speaker, text);
        }

        let top_two: Vec<String> = index
            .phrase_group(1, 2)
            .into_iter()
            .map(|(p, _)| p.to_lowercase())
            .collect();
        assert!(
            !top_two
                .iter()
                .all(|p| p.contains("charger") || p.contains("vehicle") || p.contains("station")),
            "meeting-wide background terms dominated top phrases: {top_two:?}"
        );

        let new_angle = "Regarding vehicle charger station rules, our committee must examine electrical transformer capacity, underground cable trenching, shared billing meters, peak load balancing, and private property ownership safeguards.";
        let nov = index.novelty(new_angle, Some(1));
        assert!(
            nov.ratio >= 0.80,
            "background words depressed novelty on a distinct new angle: {nov:?}"
        );
        assert!(
            nov.similarity < 0.25,
            "background words inflated lexical similarity on a distinct new angle: {nov:?}"
        );
        let keys = index.passage_keyphrases(new_angle, 3);
        assert!(
            !keys
                .iter()
                .all(|p| p.to_lowercase().contains("charger")
                    || p.to_lowercase().contains("vehicle")),
            "passage_keyphrases repeated background terms instead of new angle: {keys:?}"
        );
    }
}
