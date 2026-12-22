//! TTML and IMSC (Timed Text Markup Language, W3C TTML2 / IMSC 1.1 text
//! profile) subtitles for `<track src>`: each `<p>` becomes a cue.
//!
//! Supported: `begin` / `end` / `dur` on `body`, `div`, `p` and `span`
//! (times nest: a child's times are relative to its parent's begin), clock
//! times (`00:01:02.500`, `00:01:02:12` frames), offset times (`2.5s`,
//! `1500ms`, `2m`, `1h`, `90f`, `9000t`), `ttp:frameRate`,
//! `ttp:frameRateMultiplier`, `ttp:tickRate`, `<br/>` line breaks, and
//! `tts:textAlign` on the element or its referenced `<style>`; a referenced
//! `<region>`'s `tts:origin` / `tts:displayAlign` place the cue's line.
//! Image subtitles (IMSC image profile, `smpte:backgroundImage`) are not
//! text and are skipped.

use std::collections::HashMap;

use xmlparser::{ElementEnd, Token, Tokenizer};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct TtmlCue {
    pub(super) id: String,
    pub(super) start: f64,
    pub(super) end: f64,
    pub(super) text: String,
    pub(super) align: Option<&'static str>,
    /// Line position in percent of the video height, from the region.
    pub(super) line_percent: Option<f64>,
}

/// True when `text` is a TTML document rather than WebVTT.
pub(super) fn is_ttml(text: &str) -> bool {
    let head = text.trim_start_matches('\u{feff}').trim_start();
    if !head.starts_with('<') {
        return false;
    }
    let sample: String = head.chars().take(2048).collect();
    sample.contains("<tt") || sample.contains(":tt ") || sample.contains(":tt>")
}

#[derive(Clone, Copy)]
struct Timing {
    frame_rate: f64,
    tick_rate: f64,
}

/// One open element's time scope.
#[derive(Clone)]
struct Scope {
    name: String,
    begin: f64,
    end: f64,
    align: Option<&'static str>,
    line_percent: Option<f64>,
}

#[derive(Default)]
struct Paragraph {
    id: String,
    begin: f64,
    end: f64,
    text: String,
    align: Option<&'static str>,
    line_percent: Option<f64>,
    depth: usize,
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn align_value(value: &str) -> Option<&'static str> {
    Some(match value.trim() {
        "left" => "left",
        "right" => "right",
        "center" => "center",
        "start" => "start",
        "end" => "end",
        _ => return None,
    })
}

/// Parses a TTML time expression into seconds.
fn parse_time(value: &str, timing: Timing) -> Option<f64> {
    let value = value.trim();
    if value.contains(':') {
        let parts: Vec<&str> = value.split(':').collect();
        let number = |text: &str| text.trim().parse::<f64>().ok();
        let (hours, minutes, seconds, frames) = match parts.as_slice() {
            [h, m, s] => (number(h)?, number(m)?, number(s)?, 0.0),
            [h, m, s, f] => {
                // `ss:frames` and `ss:frames.subframes`.
                (number(h)?, number(m)?, number(s)?, number(f)?)
            }
            _ => return None,
        };
        let total = hours * 3600.0 + minutes * 60.0 + seconds + frames / timing.frame_rate;
        return total.is_finite().then_some(total);
    }
    let unit_start = value.find(|c: char| c.is_ascii_alphabetic())?;
    let (number, unit) = value.split_at(unit_start);
    let number: f64 = number.trim().parse().ok()?;
    let seconds = match unit {
        "h" => number * 3600.0,
        "m" => number * 60.0,
        "s" => number,
        "ms" => number / 1000.0,
        "f" => number / timing.frame_rate,
        "t" => number / timing.tick_rate,
        _ => return None,
    };
    seconds.is_finite().then_some(seconds)
}

/// Parses `tts:origin="10% 80%"` into the vertical percent.
fn origin_line(origin: &str, extent: Option<&str>, display_align: Option<&str>) -> Option<f64> {
    let percent = |text: &str| text.trim().strip_suffix('%')?.trim().parse::<f64>().ok();
    let y = percent(origin.split_whitespace().nth(1)?)?;
    let height = extent.and_then(|extent| percent(extent.split_whitespace().nth(1)?)).unwrap_or(0.0);
    // Cues sit at the region's bottom when the region aligns to its end.
    let line = match display_align.map(str::trim) {
        Some("after") => y + height,
        Some("center") => y + height / 2.0,
        _ => y,
    };
    Some(line.clamp(0.0, 100.0))
}

/// Parses a TTML document into cues, in document order.
pub(super) fn parse_ttml_cues(text: &str) -> Vec<TtmlCue> {
    let mut timing = Timing { frame_rate: 30.0, tick_rate: 1.0 };
    let mut styles: HashMap<String, Option<&'static str>> = HashMap::new();
    let mut regions: HashMap<String, Option<f64>> = HashMap::new();
    let mut cues = Vec::new();
    let mut scopes: Vec<Scope> = Vec::new();
    let mut paragraph: Option<Paragraph> = None;
    // Attributes of the element being opened.
    let mut name = String::new();
    let mut attributes: Vec<(String, String)> = Vec::new();
    let mut in_head = 0usize;
    let mut skip_depth: Option<usize> = None;

    let close_scope = |scopes: &mut Vec<Scope>,
                       paragraph: &mut Option<Paragraph>,
                       cues: &mut Vec<TtmlCue>| {
        let depth = scopes.len();
        if scopes.pop().is_none() {
            return;
        }
        if paragraph.as_ref().is_some_and(|p| p.depth == depth) {
            let p = paragraph.take().expect("open paragraph");
            let text = p
                .text
                .split('\n')
                .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
                .collect::<Vec<_>>()
                .join("\n");
            let text = text.trim_matches('\n').to_owned();
            if !text.is_empty() && p.end > p.begin {
                cues.push(TtmlCue {
                    id: p.id,
                    start: p.begin,
                    end: p.end,
                    text,
                    align: p.align,
                    line_percent: p.line_percent,
                });
            }
        }
    };

    for token in Tokenizer::from(text) {
        let Ok(token) = token else { break };
        match token {
            Token::ElementStart { local: element, prefix, .. } => {
                name = if prefix.is_empty() {
                    element.as_str().to_owned()
                } else {
                    format!("{}:{}", prefix.as_str(), element.as_str())
                };
                attributes.clear();
            }
            Token::Attribute { prefix, local: attribute, value, .. } => {
                let key = if prefix.is_empty() {
                    attribute.as_str().to_owned()
                } else {
                    format!("{}:{}", prefix.as_str(), attribute.as_str())
                };
                attributes.push((key, decode_entities(value.as_str())));
            }
            Token::ElementEnd { end, .. } => match end {
                ElementEnd::Open | ElementEnd::Empty => {
                    let element = local(&name).to_owned();
                    let attribute = |wanted: &str| {
                        attributes
                            .iter()
                            .find(|(key, _)| local(key) == wanted)
                            .map(|(_, value)| value.as_str())
                    };
                    let self_closing = matches!(end, ElementEnd::Empty);
                    if element == "tt" {
                        if let Some(rate) = attribute("frameRate").and_then(|v| v.trim().parse::<f64>().ok()) {
                            let multiplier = attribute("frameRateMultiplier")
                                .and_then(|v| {
                                    let mut parts = v.split_whitespace();
                                    let num: f64 = parts.next()?.parse().ok()?;
                                    let den: f64 = parts.next()?.parse().ok()?;
                                    (den > 0.0).then_some(num / den)
                                })
                                .unwrap_or(1.0);
                            if rate > 0.0 {
                                timing.frame_rate = rate * multiplier;
                            }
                        }
                        if let Some(rate) = attribute("tickRate").and_then(|v| v.trim().parse::<f64>().ok())
                            && rate > 0.0
                        {
                            timing.tick_rate = rate;
                        } else if attribute("frameRate").is_some() {
                            timing.tick_rate = timing.frame_rate;
                        }
                    }
                    if element == "head" && !self_closing {
                        in_head += 1;
                    }
                    if in_head > 0 {
                        match element.as_str() {
                            "style" => {
                                if let Some(id) = attribute("id") {
                                    styles.insert(id.to_owned(), attribute("textAlign").and_then(align_value));
                                }
                            }
                            "region" => {
                                if let Some(id) = attribute("id") {
                                    let line = attribute("origin").and_then(|origin| {
                                        origin_line(origin, attribute("extent"), attribute("displayAlign"))
                                    });
                                    regions.insert(id.to_owned(), line);
                                }
                            }
                            _ => {}
                        }
                        continue;
                    }
                    if skip_depth.is_some() {
                        if !self_closing {
                            scopes.push(Scope {
                                name: element.clone(),
                                begin: 0.0,
                                end: 0.0,
                                align: None,
                                line_percent: None,
                            });
                        }
                        continue;
                    }
                    if element == "br" {
                        if let Some(p) = paragraph.as_mut() {
                            p.text.push('\n');
                        }
                        continue;
                    }
                    if !matches!(element.as_str(), "body" | "div" | "p" | "span" | "tt") {
                        if !self_closing {
                            // An unknown element (metadata, image): its text is not a cue.
                            skip_depth = Some(scopes.len());
                            scopes.push(Scope {
                                name: element.clone(),
                                begin: 0.0,
                                end: 0.0,
                                align: None,
                                line_percent: None,
                            });
                        }
                        continue;
                    }
                    let parent = scopes.last().cloned().unwrap_or(Scope {
                        name: String::new(),
                        begin: 0.0,
                        end: f64::INFINITY,
                        align: None,
                        line_percent: None,
                    });
                    let begin = parent.begin
                        + attribute("begin").and_then(|v| parse_time(v, timing)).unwrap_or(0.0);
                    let end = match (attribute("end"), attribute("dur")) {
                        (Some(end), _) => parse_time(end, timing).map_or(parent.end, |end| parent.begin + end),
                        (None, Some(dur)) => parse_time(dur, timing).map_or(parent.end, |dur| begin + dur),
                        (None, None) => parent.end,
                    }
                    .min(parent.end);
                    let style_align = attribute("style")
                        .and_then(|ids| ids.split_whitespace().find_map(|id| styles.get(id).copied().flatten()));
                    let align = attribute("textAlign").and_then(align_value).or(style_align).or(parent.align);
                    let line_percent = attribute("region")
                        .and_then(|id| regions.get(id).copied().flatten())
                        .or(parent.line_percent);
                    if self_closing {
                        continue;
                    }
                    scopes.push(Scope { name: element.clone(), begin, end, align, line_percent });
                    if element == "p" && paragraph.is_none() {
                        paragraph = Some(Paragraph {
                            id: attribute("id").unwrap_or_default().to_owned(),
                            begin,
                            end,
                            text: String::new(),
                            align,
                            line_percent,
                            depth: scopes.len(),
                        });
                    }
                }
                ElementEnd::Close(_, closing) => {
                    let element = local(closing.as_str());
                    if element == "head" {
                        in_head = in_head.saturating_sub(1);
                        continue;
                    }
                    if in_head > 0 {
                        continue;
                    }
                    if scopes.last().is_some_and(|scope| scope.name == element) {
                        if skip_depth == Some(scopes.len() - 1) {
                            skip_depth = None;
                            scopes.pop();
                            continue;
                        }
                        close_scope(&mut scopes, &mut paragraph, &mut cues);
                    }
                }
            },
            Token::Text { text } | Token::Cdata { text, .. } => {
                if skip_depth.is_none()
                    && in_head == 0
                    && let Some(p) = paragraph.as_mut()
                {
                    p.text.push_str(&decode_entities(text.as_str()).replace('\n', " "));
                }
            }
            _ => {}
        }
    }
    cues
}

fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find('&') {
        out.push_str(&rest[..index]);
        rest = &rest[index..];
        let Some(semicolon) = rest.find(';') else { break };
        let entity = &rest[1..semicolon];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if entity.starts_with("#x") => u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32),
            _ if entity.starts_with('#') => entity[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[semicolon + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraphs_become_cues_with_nested_times() {
        let doc = r#"<?xml version="1.0"?>
<tt xmlns="http://www.w3.org/ns/ttml" xmlns:tts="http://www.w3.org/ns/ttml#styling"
    xmlns:ttp="http://www.w3.org/ns/ttml#parameter" ttp:tickRate="10000000">
  <head>
    <styling><style xml:id="s1" tts:textAlign="center"/></styling>
    <layout><region xml:id="bottom" tts:origin="10% 80%" tts:extent="80% 10%"/></layout>
  </head>
  <body><div begin="10s">
    <p begin="00:00:01.000" end="00:00:02.500" style="s1" region="bottom">Hello<br/>world &amp; all</p>
    <p begin="30000000t" dur="1s"><span>Second</span> <span>cue</span></p>
  </div></body>
</tt>"#;
        assert!(is_ttml(doc));
        let cues = parse_ttml_cues(doc);
        assert_eq!(cues.len(), 2);
        assert_eq!((cues[0].start, cues[0].end), (11.0, 12.5));
        assert_eq!(cues[0].text, "Hello\nworld & all");
        assert_eq!(cues[0].align, Some("center"));
        assert_eq!(cues[0].line_percent, Some(80.0));
        assert_eq!((cues[1].start, cues[1].end), (13.0, 14.0));
        assert_eq!(cues[1].text, "Second cue");
    }

    #[test]
    fn frame_times_use_the_frame_rate() {
        let timing = Timing { frame_rate: 25.0, tick_rate: 1.0 };
        assert_eq!(parse_time("00:00:01:05", timing), Some(1.2));
        assert_eq!(parse_time("50f", timing), Some(2.0));
        assert_eq!(parse_time("1500ms", timing), Some(1.5));
    }
}
