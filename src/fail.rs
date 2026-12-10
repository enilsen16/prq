//! The one shape a failed run reports on stderr, so a caller can branch on a code
//! and an exit status instead of reading the words.
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Code {
    Failed,
    Usage,
    Auth,
    Retry,
    Refused,
}

impl Code {
    pub fn exit(self) -> i32 {
        match self {
            Code::Failed => 1,
            Code::Usage => 2,
            Code::Auth => 3,
            Code::Retry => 4,
            Code::Refused => 5,
        }
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Failure {
    pub code: Code,
    pub message: String,
    pub hint: Option<String>,
    pub retryable: bool,
}

#[derive(Serialize)]
struct Envelope<'a> {
    error: &'a Failure,
}

impl Failure {
    fn new(code: Code, message: impl Into<String>, hint: Option<&str>) -> Failure {
        Failure {
            code,
            message: message.into(),
            hint: hint.map(str::to_string),
            retryable: code == Code::Retry,
        }
    }

    pub fn usage(message: impl Into<String>) -> Failure {
        Failure::new(Code::Usage, message, Some("see prq --help"))
    }

    pub fn refused(message: impl Into<String>) -> Failure {
        Failure::new(Code::Refused, message, None)
    }

    /// Sorts an error by its words. gh, bb and the judge name sign-in and throttling
    /// problems in known ways, and anything else is a plain failure.
    pub fn from_message(message: impl Into<String>) -> Failure {
        let message = message.into();
        let m = message.to_lowercase();
        let status = m
            .split_once("http ")
            .and_then(|(_, rest)| rest.get(..3)?.parse::<u16>().ok());
        let throttled = m.contains("rate limit") || m.contains("abuse detection");
        let (code, hint) = if m.contains("aws_bearer_token_bedrock") {
            (Code::Auth, "set AWS_BEARER_TOKEN_BEDROCK")
        } else if throttled
            || matches!(status, Some(408 | 429 | 500 | 502 | 503 | 504))
            // gh and Go word a network that is down or still coming up in these ways.
            || [
                "timed out",
                "timeout",
                "connection reset",
                "connection refused",
                "could not resolve host",
                "no such host",
                "error connecting to",
                "network is unreachable",
                "no route to host",
            ]
            .iter()
            .any(|w| m.contains(w))
        {
            (Code::Retry, "try again in a few minutes")
        } else if matches!(status, Some(401 | 403))
            || ["gh auth login", "bad credentials", "not logged in"]
                .iter()
                .any(|w| m.contains(w))
        {
            let cli = if m.starts_with("bb ") { "bb" } else { "gh" };
            return Failure::new(
                Code::Auth,
                message,
                Some(&format!(
                    "the {cli} sign-in is missing or lacks access: check `{cli} auth status`"
                )),
            );
        } else {
            return Failure::new(Code::Failed, message, None);
        };
        Failure::new(code, message, Some(hint))
    }

    pub fn exit(&self) -> i32 {
        self.code.exit()
    }

    /// One line, `{"error": {...}}`.
    pub fn to_json(&self) -> String {
        serde_json::to_string(&Envelope { error: self }).unwrap_or_else(|_| {
            format!(
                r#"{{"error":{{"code":"failed","message":{:?}}}}}"#,
                self.message
            )
        })
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Failure {
        Failure::from_message(message)
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Failure {
        Failure::from_message(message)
    }
}

#[cfg(test)]
mod tests {
    use super::{Code, Failure};

    fn code(message: &str) -> Code {
        Failure::from_message(message).code
    }

    #[test]
    fn sign_in_problems_are_auth() {
        assert_eq!(code("gh api: HTTP 401: Bad credentials"), Code::Auth);
        assert_eq!(
            code("gh api: To get started with GitHub CLI, please run:  gh auth login"),
            Code::Auth
        );
        assert_eq!(
            code("gh api: Resource not accessible (HTTP 403)"),
            Code::Auth
        );
        assert_eq!(code("bb api /repositories: HTTP 401"), Code::Auth);
        assert_eq!(
            code("the judge needs AWS_BEARER_TOKEN_BEDROCK in the environment"),
            Code::Auth
        );
    }

    #[test]
    fn throttling_and_network_errors_are_retry() {
        assert_eq!(
            code("gh api: API rate limit exceeded for user (HTTP 403)"),
            Code::Retry,
            "a rate limit is a 403 on GitHub, and it is not a sign-in problem"
        );
        assert_eq!(code("gh api: HTTP 502: Bad Gateway"), Code::Retry);
        assert_eq!(code("bb api /pullrequests: HTTP 429"), Code::Retry);
        assert_eq!(code("gh api: dial tcp: i/o timed out"), Code::Retry);
        assert!(Failure::from_message("gh api: HTTP 503").retryable);
    }

    #[test]
    fn a_network_that_is_not_up_yet_is_retry() {
        for m in [
            "gh api: error connecting to api.github.com\ncheck your internet connection or https://githubstatus.com",
            "gh api: dial tcp: lookup api.github.com: no such host",
            "gh api: dial tcp 140.82.112.6:443: connect: network is unreachable",
            "gh api: dial tcp 140.82.112.6:443: connect: no route to host",
            "gh api: dial tcp 140.82.112.6:443: i/o timeout",
            "gh api: net/http: TLS handshake timeout",
        ] {
            assert_eq!(code(m), Code::Retry, "{m}");
        }
    }

    #[test]
    fn anything_else_is_a_plain_failure_with_no_hint() {
        let f = Failure::from_message("gh api: HTTP 404: Not Found");
        assert_eq!((f.code, f.hint, f.retryable), (Code::Failed, None, false));
        assert_eq!(code("bad GitHub response: EOF"), Code::Failed);
    }

    #[test]
    fn the_hint_names_the_cli_that_failed() {
        let hint = |m| Failure::from_message(m).hint.unwrap();
        assert!(hint("bb api /x: HTTP 401").contains("bb auth status"));
        assert!(hint("gh api: HTTP 401").contains("gh auth status"));
    }

    #[test]
    fn each_code_has_its_own_exit_status() {
        let all = [
            Code::Failed,
            Code::Usage,
            Code::Auth,
            Code::Retry,
            Code::Refused,
        ];
        let mut exits: Vec<i32> = all.iter().map(|c| c.exit()).collect();
        exits.dedup();
        assert_eq!(exits, vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn the_envelope_is_one_line_with_stable_names() {
        let v: serde_json::Value =
            serde_json::from_str(&Failure::usage("unknown argument --x").to_json()).unwrap();
        assert_eq!(v["error"]["code"], "usage");
        assert_eq!(v["error"]["message"], "unknown argument --x");
        assert_eq!(v["error"]["hint"], "see prq --help");
        assert_eq!(v["error"]["retryable"], false);
        assert!(!Failure::refused("no").to_json().contains('\n'));
    }
}
