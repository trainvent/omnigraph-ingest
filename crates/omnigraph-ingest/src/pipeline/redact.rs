use regex::Regex;
use std::sync::LazyLock;
const REDACTED: &str = "[REDACTED_CREDENTIAL]";
static PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
    r"-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----[\s\S]*?-----END (?:RSA |EC |OPENSSH )?PRIVATE KEY-----",
    r"\b(?:sk_live_|sk_test_|ghp_|github_pat_)[A-Za-z0-9_]{20,}\b",
    r"\bAKIA[0-9A-Z]{16}\b",r"\bsk-[A-Za-z0-9_-]{30,}\b",
    r#"(?i)[?&](?:access_token|refresh_token|id_token|auth_token|reset_token|verification_token|newuseremail|token|code|key|otp)=[^&\s<>"']+"#,
].into_iter().map(|pattern|Regex::new(pattern).expect("valid credential pattern")).collect()
});
static SUBJECT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(verification code|security code|one.time (?:code|password)|password reset|reset your password|confirm your (?:signup|email|account)|anmeldecode|einmalpasswort|bestätigungscode|passwort zurücksetzen)").expect("valid subject pattern")
});
static AUTH_CODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:one.time\s+(?:code|password)|(?:verification|security|login|sign.in|authentication)\s+code|anmeldecode|einmalpasswort|bestätigungscode)\s*(?:(?:is|ist|lautet)\s*)?:?\s*[0-9]{4,10}\b").expect("valid authentication code pattern")
});

pub fn credential_email(subject: &str, body: &str) -> bool {
    credential_subject(subject) || AUTH_CODE.is_match(body)
}

pub fn cached_credential_email(text: &str) -> bool {
    let subject = text
        .lines()
        .find_map(|line| {
            line.get(..8)
                .filter(|prefix| prefix.eq_ignore_ascii_case("Subject:"))
                .map(|_| line[8..].trim())
        })
        .unwrap_or("");
    credential_email(subject, text)
}
pub fn text(input: &str) -> (String, usize) {
    let mut value = input.replace('\0', "");
    let mut count = 0;
    for pattern in PATTERNS.iter() {
        count += pattern.find_iter(&value).count();
        value = pattern.replace_all(&value, REDACTED).into_owned();
    }
    count += AUTH_CODE.find_iter(&value).count();
    value = AUTH_CODE.replace_all(&value, REDACTED).into_owned();
    (value.trim().to_owned(), count)
}
pub fn credential_subject(subject: &str) -> bool {
    SUBJECT.is_match(subject)
}
