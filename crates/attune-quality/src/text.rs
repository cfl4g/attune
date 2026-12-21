//! How text is compared: lower case words of letters and digits only, as the
//! live end-to-end test reads the screen (`attune-app/tests/live.rs`): "Off-
//! site," is "offsite" and "It's" is "its". `%` is the word "percent", so
//! "10%" and "ten percent" differ only in the number. Numbers are not
//! spelled out.

pub fn words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .flat_map(|word| {
            let percent = word.contains('%');
            let word: String = word
                .chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect();
            [Some(word), percent.then(|| "percent".to_string())]
        })
        .flatten()
        .filter(|word| !word.is_empty())
        .collect()
}
