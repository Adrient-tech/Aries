//! declarativeNetRequest rules turned into content-blocker filter lines
//! (Adblock Plus syntax, as read by `aries-content-blocker`).
//!
//! Only rules that map faithfully are converted: `block` and `allow` actions
//! with a `urlFilter`, optional `resourceTypes`, `domainType` and
//! `initiatorDomains`. Redirects, header changes, `regexFilter` and
//! `requestDomains` have no equivalent and are skipped; [`convert`] reports
//! how many.

use serde_json::Value;

/// Filter lines for the rules in `rules` (a JSON array) and the number of
/// rules that could not be converted.
pub fn convert(rules: &Value) -> (Vec<String>, usize) {
    let mut lines = Vec::new();
    let mut skipped = 0;
    for rule in rules.as_array().into_iter().flatten() {
        match convert_rule(rule) {
            Some(line) => lines.push(line),
            None => skipped += 1,
        }
    }
    (lines, skipped)
}

fn convert_rule(rule: &Value) -> Option<String> {
    let allow = match rule["action"]["type"].as_str()? {
        "block" => false,
        "allow" | "allowAllRequests" => true,
        _ => return None,
    };
    let condition = &rule["condition"];
    if condition.get("regexFilter").is_some()
        || condition.get("requestDomains").is_some()
        || condition.get("excludedRequestDomains").is_some()
        || condition.get("requestMethods").is_some()
        || condition.get("tabIds").is_some()
    {
        return None;
    }
    let pattern = condition["urlFilter"].as_str()?;
    if pattern.is_empty() {
        return None;
    }
    let mut options: Vec<String> = Vec::new();
    let types: Vec<&str> = condition["resourceTypes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    for kind in types {
        options.push(
            match kind {
                "main_frame" => "document",
                "sub_frame" => "subdocument",
                "stylesheet" => "stylesheet",
                "script" => "script",
                "image" => "image",
                "font" => "font",
                "object" => "object",
                "xmlhttprequest" => "xmlhttprequest",
                "ping" => "ping",
                "media" => "media",
                "websocket" => "websocket",
                _ => "other",
            }
            .to_owned(),
        );
    }
    match condition["domainType"].as_str() {
        Some("thirdParty") => options.push("third-party".to_owned()),
        Some("firstParty") => options.push("~third-party".to_owned()),
        _ => {}
    }
    let mut domains: Vec<String> = condition["initiatorDomains"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    domains.extend(
        condition["excludedInitiatorDomains"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|domain| format!("~{domain}")),
    );
    if !domains.is_empty() {
        options.push(format!("domain={}", domains.join("|")));
    }
    if condition["isUrlFilterCaseSensitive"].as_bool() == Some(true) {
        options.push("match-case".to_owned());
    }
    let mut line = String::new();
    if allow {
        line.push_str("@@");
    }
    line.push_str(pattern);
    if !options.is_empty() {
        line.push('$');
        line.push_str(&options.join(","));
    }
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn converts_block_and_skips_redirect() {
        let rules = json!([
            {"id":1,"action":{"type":"block"},"condition":{"urlFilter":"||ads.test^","resourceTypes":["script","image"],"domainType":"thirdParty"}},
            {"id":2,"action":{"type":"redirect"},"condition":{"urlFilter":"x"}},
            {"id":3,"action":{"type":"allow"},"condition":{"urlFilter":"||ok.test^","initiatorDomains":["a.test"]}}
        ]);
        let (lines, skipped) = convert(&rules);
        assert_eq!(skipped, 1);
        assert_eq!(lines[0], "||ads.test^$script,image,third-party");
        assert_eq!(lines[1], "@@||ok.test^$domain=a.test");
    }
}
