use scraper::{ElementRef, Html, Selector};
use std::sync::LazyLock;

/// Article text kept from a page; the prompt truncates it further.
const MAX_TEXT_CHARS: usize = 4000;

struct Selectors {
    og_site_name: Option<Selector>,
    og_title: Option<Selector>,
    twitter_title: Option<Selector>,
    title: Option<Selector>,
    og_description: Option<Selector>,
    description: Option<Selector>,
    twitter_description: Option<Selector>,
    paragraph: Option<Selector>,
    containers: [Option<Selector>; 4],
}

static SELECTORS: LazyLock<Selectors> = LazyLock::new(|| Selectors {
    og_site_name: Selector::parse(r#"meta[property="og:site_name"]"#).ok(),
    og_title: Selector::parse(r#"meta[property="og:title"]"#).ok(),
    twitter_title: Selector::parse(r#"meta[name="twitter:title"]"#).ok(),
    title: Selector::parse("title").ok(),
    og_description: Selector::parse(r#"meta[property="og:description"]"#).ok(),
    description: Selector::parse(r#"meta[name="description"]"#).ok(),
    twitter_description: Selector::parse(r#"meta[name="twitter:description"]"#).ok(),
    paragraph: Selector::parse("p").ok(),
    containers: [
        Selector::parse("article").ok(),
        Selector::parse("main").ok(),
        Selector::parse("[role=main]").ok(),
        Selector::parse("body").ok(),
    ],
});

/// What a page says about itself, as far as its HTML shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebPage {
    pub site_name: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    /// Paragraphs of the article, collapsed to one line and capped at
    /// `MAX_TEXT_CHARS`.
    pub text: Option<String>,
}

impl WebPage {
    /// Read Open Graph and standard metadata, and the paragraphs of the
    /// first `article`, `main`, or `body` element that has any.
    pub fn parse(html: &str) -> Self {
        let document = Html::parse_document(html);
        let selectors = &*SELECTORS;
        Self {
            site_name: meta(&document, selectors.og_site_name.as_ref()),
            title: meta(&document, selectors.og_title.as_ref())
                .or_else(|| meta(&document, selectors.twitter_title.as_ref()))
                .or_else(|| first_text(&document, selectors.title.as_ref())),
            description: meta(&document, selectors.og_description.as_ref())
                .or_else(|| meta(&document, selectors.description.as_ref()))
                .or_else(|| meta(&document, selectors.twitter_description.as_ref())),
            text: article_text(&document, selectors),
        }
    }
}

fn meta(document: &Html, selector: Option<&Selector>) -> Option<String> {
    document
        .select(selector?)
        .filter_map(|element| element.attr("content"))
        .find_map(one_line)
}

fn first_text(document: &Html, selector: Option<&Selector>) -> Option<String> {
    document
        .select(selector?)
        .find_map(|element| one_line(&element.text().collect::<String>()))
}

fn article_text(document: &Html, selectors: &Selectors) -> Option<String> {
    let paragraph = selectors.paragraph.as_ref()?;
    selectors
        .containers
        .iter()
        .filter_map(Option::as_ref)
        .find_map(|container| {
            document
                .select(container)
                .find_map(|element| paragraphs(element, paragraph))
        })
}

/// The paragraphs inside `container`, joined until `MAX_TEXT_CHARS`.
fn paragraphs(container: ElementRef<'_>, paragraph: &Selector) -> Option<String> {
    let mut text = String::new();
    let mut raw = String::new();
    let mut char_count = 0_usize;

    for element in container.select(paragraph) {
        raw.clear();
        for piece in element.text() {
            raw.push_str(piece);
        }
        for word in raw.split_whitespace() {
            if !text.is_empty() {
                if char_count >= MAX_TEXT_CHARS {
                    return Some(text);
                }
                text.push(' ');
                char_count = char_count.saturating_add(1);
            }
            for ch in word.chars() {
                if char_count >= MAX_TEXT_CHARS {
                    return Some(text);
                }
                text.push(ch);
                char_count = char_count.saturating_add(1);
            }
        }
    }
    (!text.is_empty()).then_some(text)
}

fn one_line(text: &str) -> Option<String> {
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    (!line.is_empty()).then_some(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use claims::{assert_none, assert_some, assert_some_eq};

    #[test]
    fn prefers_open_graph_metadata_and_article_paragraphs() {
        let page = WebPage::parse(
            r#"<!doctype html>
            <html><head>
              <title>Fallback title</title>
              <meta property="og:site_name" content="The Race">
              <meta property="og:title" content="  Haas   upgrade explained ">
              <meta name="description" content="Plain description">
              <meta property="og:description" content="OG description">
            </head><body>
              <nav><p>Home</p></nav>
              <article>
                <h1>Haas upgrade</h1>
                <p>The new floor
                   arrives in Monza.</p>
                <p> </p>
                <p>It is <em>worth</em> two tenths.</p>
              </article>
              <script>trackEverything()</script>
            </body></html>"#,
        );

        assert_eq!(
            page,
            WebPage {
                site_name: Some("The Race".to_owned()),
                title: Some("Haas upgrade explained".to_owned()),
                description: Some("OG description".to_owned()),
                text: Some("The new floor arrives in Monza. It is worth two tenths.".to_owned()),
            }
        );
    }

    #[test]
    fn falls_back_to_standard_metadata_and_body_paragraphs() {
        let page = WebPage::parse(
            r#"<html><head>
              <title> My blog </title>
              <meta name="description" content="About things">
            </head><body><div><p>Only paragraph.</p></div></body></html>"#,
        );

        assert_some_eq!(page.title, "My blog");
        assert_some_eq!(page.description, "About things");
        assert_some_eq!(page.text, "Only paragraph.");
        assert_none!(page.site_name);
    }

    #[test]
    fn skips_an_article_without_paragraphs() {
        let page =
            WebPage::parse("<body><article><div>teaser</div></article><p>Body text.</p></body>");

        assert_some_eq!(page.text, "Body text.");
    }

    #[test]
    fn caps_article_text() {
        let paragraph = format!("<p>{}</p>", "word ".repeat(500));
        let page = WebPage::parse(&format!("<article>{}</article>", paragraph.repeat(5)));

        let text = assert_some!(page.text);
        assert_eq!(text.chars().count(), MAX_TEXT_CHARS);
    }

    #[test]
    fn empty_page_has_nothing() {
        assert_eq!(WebPage::parse(""), WebPage::default());
    }
}
