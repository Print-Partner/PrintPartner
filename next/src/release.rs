use serde_json::{Value, json};

pub const SCHEMA: u32 = 4;
fn metadata(version: &str, channel: &str) -> Value {
    let (track, tag) = match channel {
        "stable" => ("stable", format!("desktop-v{version}")),
        s if s
            .strip_prefix("beta.")
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|n| n > 0 && s == format!("beta.{n}")) =>
        {
            ("beta", format!("desktop-v{version}-{s}"))
        }
        _ => ("development", format!("desktop-v{version}-dev")),
    };
    json!({"name":"Print Partner","identifier":"com.poitee.printpartner","version":version,"channel":track,"tag":tag,
    "platform":std::env::consts::OS,"architecture":std::env::consts::ARCH,"schema":SCHEMA,"reads_from":1})
}
pub fn identity() -> Value {
    metadata(
        env!("CARGO_PKG_VERSION"),
        option_env!("PP_RELEASE_CHANNEL").unwrap_or("development"),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tracks() {
        assert_eq!(metadata("1.3.0", "beta.6")["tag"], "desktop-v1.3.0-beta.6");
        assert_eq!(metadata("1.3.0", "stable")["tag"], "desktop-v1.3.0");
        assert_eq!(metadata("1.3.0", "beta.00")["channel"], "development");
        assert_eq!(metadata("1.3.0", "other")["channel"], "development");
    }
}
