//! Reader mode and the view-source page.
//!
//! Reader mode runs [`EXTRACT_SCRIPT`] in the page. The script scores the
//! paragraphs' parents by text density, link density and class names (the
//! idea of Mozilla's Readability, written fresh and much smaller), picks the
//! best block and rebuilds it from a short list of safe tags. [`Article`]
//! holds the result and [`Article::to_html`] lays it out as a clean page with
//! a content security policy that forbids scripts, so even a page that lies
//! to the extractor cannot run code in the reader.
//!
//! Both pages are returned as `data:` addresses (see [`data_url`]) that the
//! window opens in a tab.

use serde_json::Value;

/// Longest reader or source page, in bytes of HTML, so the `data:` address
/// stays inside the engine's URL limit.
const MAX_PAGE_BYTES: usize = 600_000;

/// Runs in the page. Returns `{ok, title, byline, site, lang, html, length,
/// readable}`; `ok` is false when no article-like block was found.
pub const EXTRACT_SCRIPT: &str = r#"(function(){try{
var BAD=/comment|combx|disqus|foot|header|menu|meta|nav|related|share|social|sidebar|sponsor|promo|advert|banner|cookie|popup|modal|newsletter|subscribe/i;
var GOOD=/article|body|content|entry|main|page|post|story|text|blog/i;
var SKIP={SCRIPT:1,STYLE:1,NOSCRIPT:1,NAV:1,ASIDE:1,FOOTER:1,FORM:1,IFRAME:1,BUTTON:1,SVG:1,CANVAS:1,TEMPLATE:1,INPUT:1,SELECT:1,TEXTAREA:1,VIDEO:1,AUDIO:1,OBJECT:1,EMBED:1};
var KEEP={P:1,H1:1,H2:1,H3:1,H4:1,H5:1,H6:1,UL:1,OL:1,LI:1,BLOCKQUOTE:1,PRE:1,CODE:1,FIGURE:1,FIGCAPTION:1,STRONG:1,EM:1,B:1,I:1,BR:1,A:1,IMG:1,SUB:1,SUP:1,TABLE:1,THEAD:1,TBODY:1,TR:1,TH:1,TD:1};
function txt(e){return (e.textContent||'').replace(/\s+/g,' ').trim();}
function cls(n){var c=n.className;if(typeof c!=='string')c='';return c+' '+(n.id||'');}
function esc(s){return String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;');}
function abs(u){try{var x=new URL(u,document.baseURI);return (x.protocol==='http:'||x.protocol==='https:')?x.href:'';}catch(e){return '';}}
var scores=new Map();
var ps=document.querySelectorAll('p,pre');
for(var i=0;i<ps.length;i++){var p=ps[i],t=txt(p);if(t.length<25)continue;
 var par=p.parentElement;if(!par)continue;
 var s=1+t.split(/[,\u3001\uff0c]/).length+Math.min(Math.floor(t.length/100),3);
 [[par,1],[par.parentElement,0.5]].forEach(function(pair){var n=pair[0];
  if(!n||n===document.body||n===document.documentElement)return;
  if(!scores.has(n)){var init=0,id=cls(n);if(GOOD.test(id))init+=25;if(BAD.test(id))init-=25;
   if(n.tagName==='ARTICLE')init+=20;if(n.tagName==='MAIN')init+=10;scores.set(n,init);}
  scores.set(n,scores.get(n)+s*pair[1]);});}
var best=null,bs=0;
scores.forEach(function(v,n){var lt=txt(n).length,la=0,as=n.querySelectorAll('a');
 for(var k=0;k<as.length;k++)la+=txt(as[k]).length;
 v=v*(1-(lt?la/lt:1));if(v>bs){bs=v;best=n;}});
if(!best)return{ok:false};
var out=[];
function walk(n){
 if(n.nodeType===3){out.push(esc(n.nodeValue));return;}
 if(n.nodeType!==1)return;
 var tag=n.tagName;
 if(SKIP[tag]||n.hidden||n.getAttribute('aria-hidden')==='true')return;
 if(BAD.test(cls(n))&&txt(n).length<300&&tag!=='P')return;
 var low=tag.toLowerCase();
 if(tag==='IMG'){var src=abs(n.currentSrc||n.getAttribute('src')||'');
  if(src)out.push('<img src="'+esc(src)+'" alt="'+esc(n.getAttribute('alt')||'')+'">');return;}
 if(!KEEP[tag]){for(var c=n.firstChild;c;c=c.nextSibling)walk(c);return;}
 if(tag==='BR'){out.push('<br>');return;}
 if(tag==='A'){var h=abs(n.getAttribute('href')||'');out.push(h?'<a href="'+esc(h)+'">':'<span>');}
 else out.push('<'+low+'>');
 for(var c2=n.firstChild;c2;c2=c2.nextSibling)walk(c2);
 out.push(tag==='A'&&!abs(n.getAttribute('href')||'')?'</span>':'</'+low+'>');}
walk(best);
var html=out.join('');
function meta(names){for(var i=0;i<names.length;i++){var m=document.querySelector('meta[property="'+names[i]+'"],meta[name="'+names[i]+'"]');
 if(m&&m.content)return m.content;}return '';}
var h1=document.querySelector('h1');
var title=meta(['og:title','twitter:title'])||(h1?txt(h1):'')||document.title||'';
var length=txt(best).length;
return{ok:html.length>0,title:title,byline:meta(['author','article:author']),site:meta(['og:site_name']),
 lang:document.documentElement.lang||'',html:html.slice(0,500000),length:length,
 readable:length>500&&ps.length>=3};
}catch(e){return{ok:false,error:String(e)};}})()"#;

/// Cheap check run on page load: is there anything to read? Returns a bool.
pub const READABLE_SCRIPT: &str = "(function(){try{var p=document.querySelectorAll('p'),n=0;\
for(var i=0;i<p.length;i++){if((p[i].textContent||'').trim().length>80)n++;}return n>=3;}catch(e){return false;}})()";

/// Runs in the page. Fetches the document again for its original text when
/// the engine allows a synchronous request, else uses the live document.
pub const SOURCE_SCRIPT: &str = "(function(){try{var x=new XMLHttpRequest();x.open('GET',location.href,false);\
x.send();if(x.status>=200&&x.status<300&&x.responseText)return x.responseText;}catch(e){}\
return '<!DOCTYPE html>\\n'+document.documentElement.outerHTML;})()";

/// What the extractor found.
#[derive(Clone, Debug, Default)]
pub struct Article {
    pub title: String,
    pub byline: String,
    pub site: String,
    pub lang: String,
    pub html: String,
    pub url: String,
}

impl Article {
    /// Reads the script's result (`value` may still be wrapped as
    /// `{"result": {"value": ...}}` by the protocol). `None` when the page
    /// has nothing to read or the markup is not acceptable.
    pub fn from_script_value(value: &Value, url: &str) -> Option<Article> {
        let value = value
            .pointer("/result/value")
            .or_else(|| value.get("value"))
            .unwrap_or(value);
        if !value.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            return None;
        }
        let text = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned()
        };
        let article = Article {
            title: text("title"),
            byline: text("byline"),
            site: text("site"),
            lang: text("lang"),
            html: text("html"),
            url: url.to_owned(),
        };
        // The markup comes from a page's script, so it is checked again here.
        let lower = article.html.to_ascii_lowercase();
        let unsafe_markup = ["<script", "<iframe", "<object", "<embed", "<style", "<link", "<meta", "javascript:", " on"]
            .iter()
            .any(|needle| lower.contains(needle) && (*needle != " on" || has_event_attribute(&lower)));
        (!article.html.is_empty() && !unsafe_markup).then_some(article)
    }

    /// The reader page. `dark` follows the window's palette.
    pub fn to_html(&self, dark: bool) -> String {
        let (background, ink, muted, link) = if dark {
            ("#1b1b1f", "#e6e6ea", "#9a9aa4", "#8ab4ff")
        } else {
            ("#fbfbf8", "#1d1d1f", "#6b6b73", "#1a5fd0")
        };
        let mut html = String::with_capacity(self.html.len() + 2048);
        html.push_str("<!DOCTYPE html><html lang=\"");
        html.push_str(&escape_html(&self.lang));
        html.push_str("\"><head><meta charset=\"utf-8\">");
        // No scripts, no frames, no forms: only images may load.
        html.push_str("<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src http: https: data:; style-src 'unsafe-inline'\">");
        html.push_str("<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>");
        html.push_str(&escape_html(&self.title));
        html.push_str("</title><style>");
        html.push_str(&format!(
            "body{{margin:0;background:{background};color:{ink};font:19px/1.7 Georgia,'Times New Roman',serif}}\
             main{{max-width:680px;margin:0 auto;padding:48px 24px 96px}}\
             h1.t{{font:700 34px/1.2 system-ui,sans-serif;margin:0 0 12px}}\
             .by{{font:14px system-ui,sans-serif;color:{muted};margin-bottom:32px}}\
             h1,h2,h3,h4{{font-family:system-ui,sans-serif;line-height:1.25;margin:1.6em 0 .5em}}\
             a{{color:{link}}}img{{max-width:100%;height:auto;border-radius:6px}}\
             blockquote{{margin:1em 0;padding-left:1em;border-left:3px solid {muted};color:{muted}}}\
             pre{{overflow:auto;padding:12px;background:rgba(127,127,127,.12);border-radius:6px;font-size:15px}}\
             code{{font-family:ui-monospace,monospace;font-size:.9em}}\
             table{{border-collapse:collapse}}td,th{{border:1px solid {muted};padding:4px 8px}}\
             figcaption{{font:14px system-ui,sans-serif;color:{muted}}}"
        ));
        html.push_str("</style></head><body><main><h1 class=\"t\">");
        html.push_str(&escape_html(&self.title));
        html.push_str("</h1><div class=\"by\">");
        let mut parts: Vec<String> = Vec::new();
        if !self.byline.is_empty() {
            parts.push(escape_html(&self.byline));
        }
        if !self.site.is_empty() {
            parts.push(escape_html(&self.site));
        }
        html.push_str(&parts.join(" · "));
        html.push_str("</div>");
        html.push_str(&self.html);
        html.push_str("</main></body></html>");
        html
    }
}

/// True when `lower` has ` on<name>=` inside a tag (an event handler).
fn has_event_attribute(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut from = 0;
    while let Some(found) = lower[from..].find(" on") {
        let start = from + found + 3;
        let mut end = start;
        while end < bytes.len() && bytes[end].is_ascii_lowercase() {
            end += 1;
        }
        if end > start && bytes.get(end) == Some(&b'=') {
            return true;
        }
        from = start;
    }
    false
}

pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

/// The view-source page: the text with line numbers, monospace, wrapped.
/// `shown_url` is the address in the title.
pub fn view_source_html(shown_url: &str, source: &str) -> String {
    let mut text = source;
    let mut cut = false;
    if text.len() > MAX_PAGE_BYTES / 2 {
        let mut end = MAX_PAGE_BYTES / 2;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text = &text[..end];
        cut = true;
    }
    let mut body = String::with_capacity(text.len() * 2);
    for (index, line) in text.lines().enumerate() {
        body.push_str(&format!(
            "<div class=\"l\"><span class=\"n\">{}</span><span class=\"c\">{}</span></div>",
            index + 1,
            escape_html(line)
        ));
    }
    if cut {
        body.push_str("<div class=\"l\"><span class=\"n\"></span><span class=\"c\">… (the rest is not shown)</span></div>");
    }
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'\">\
         <title>Source of {title}</title><style>\
         body{{margin:0;background:#fff;color:#1d1d1f;font:13px/1.5 ui-monospace,monospace}}\
         .h{{padding:8px 12px;background:#f2f2f5;border-bottom:1px solid #ddd;font:12px system-ui,sans-serif;color:#555}}\
         .l{{display:flex}}.n{{flex:none;width:56px;padding-right:12px;text-align:right;color:#999;user-select:none}}\
         .c{{white-space:pre-wrap;word-break:break-all;flex:1}}\
         </style></head><body><div class=\"h\">view-source: {title}</div>{body}</body></html>",
        title = escape_html(shown_url),
    )
}

/// A `data:` address that shows `html`. Fails when the page is too big.
pub fn data_url(html: &str) -> Option<String> {
    if html.len() > MAX_PAGE_BYTES {
        return None;
    }
    let mut url = String::with_capacity(html.len() + 64);
    url.push_str("data:text/html;charset=utf-8,");
    for byte in html.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            url.push(byte as char);
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    Some(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_markup_that_can_run_code() {
        let value = serde_json::json!({"ok": true, "title": "t", "html": "<p onclick=\"x()\">hi</p>"});
        assert!(Article::from_script_value(&value, "https://a.example/").is_none());
        let value = serde_json::json!({"ok": true, "title": "t", "html": "<p>hi on the road</p>"});
        assert!(Article::from_script_value(&value, "https://a.example/").is_some());
    }

    #[test]
    fn data_url_escapes_everything_unusual() {
        assert_eq!(data_url("a b<").unwrap(), "data:text/html;charset=utf-8,a%20b%3C");
    }
}
