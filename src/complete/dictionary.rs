//! Completion for the two languages that have no server here: the names
//! HTML and CSS are made of, as fixed lists, and where in a document each
//! list applies.
//!
//! A tag's name after `<`, an attribute's inside the tag, the values of a
//! few attributes that take one of a set, a property's name in a rule and
//! the keywords of the properties that take one. Nothing else: no
//! abbreviations, no snippets.

use super::{Candidate, Source};
use crate::syntax::Language;
use crate::text::buffer::markup::{self, Spot};
use crate::text::rope::Rope;

/// How far back from the caret the text is read to tell where it is.
pub const REACH: usize = 64 * 1024;

/// Above any plain word, so the name that belongs here leads.
pub const WEIGHT: f32 = 0.95;
/// Below everything a server offers (its last items weigh 0.5), for a
/// language that has one after all.
pub const WEIGHT_UNDER_SERVER: f32 = 0.4;

/// A little above [`WEIGHT`], for the elements most pages are made of:
/// `<b` should lead with `body` and `button`, not `bdi`.
const WEIGHT_EVERYDAY: f32 = 1.0;

const EVERYDAY_ELEMENTS: &[&str] = &[
    "a", "body", "br", "button", "div", "footer", "form", "h1", "h2", "h3", "head", "header",
    "html", "img", "input", "label", "li", "link", "main", "meta", "nav", "ol", "option", "p",
    "script", "section", "select", "span", "style", "table", "td", "textarea", "th", "title", "tr",
    "ul",
];

const ELEMENTS: &[&str] = &[
    "a",
    "abbr",
    "address",
    "area",
    "article",
    "aside",
    "audio",
    "b",
    "base",
    "bdi",
    "bdo",
    "blockquote",
    "body",
    "br",
    "button",
    "canvas",
    "caption",
    "cite",
    "code",
    "col",
    "colgroup",
    "data",
    "datalist",
    "dd",
    "del",
    "details",
    "dfn",
    "dialog",
    "div",
    "dl",
    "dt",
    "em",
    "embed",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "i",
    "iframe",
    "img",
    "input",
    "ins",
    "kbd",
    "label",
    "legend",
    "li",
    "link",
    "main",
    "map",
    "mark",
    "menu",
    "meta",
    "meter",
    "nav",
    "noscript",
    "object",
    "ol",
    "optgroup",
    "option",
    "output",
    "p",
    "picture",
    "pre",
    "progress",
    "q",
    "rp",
    "rt",
    "ruby",
    "s",
    "samp",
    "script",
    "search",
    "section",
    "select",
    "slot",
    "small",
    "source",
    "span",
    "strong",
    "style",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "template",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "time",
    "title",
    "tr",
    "track",
    "u",
    "ul",
    "var",
    "video",
    "wbr",
];

/// Attributes every element takes. One that ends in `-` is the start of a
/// family (`data-`), completed as far as that.
const GLOBAL_ATTRIBUTES: &[&str] = &[
    "class",
    "id",
    "style",
    "title",
    "hidden",
    "tabindex",
    "lang",
    "dir",
    "role",
    "data-",
    "aria-label",
    "aria-labelledby",
    "aria-describedby",
    "aria-hidden",
    "aria-expanded",
    "aria-controls",
    "aria-current",
    "aria-live",
    "aria-disabled",
    "aria-selected",
    "aria-checked",
    "aria-pressed",
    "aria-haspopup",
    "aria-required",
    "aria-invalid",
    "aria-modal",
    "contenteditable",
    "draggable",
    "spellcheck",
    "translate",
    "autofocus",
    "inert",
    "popover",
    "slot",
    "accesskey",
    "enterkeyhint",
    "inputmode",
];

/// Attributes that are there or not, and take no value.
const BOOLEAN_ATTRIBUTES: &[&str] = &[
    "hidden",
    "disabled",
    "required",
    "checked",
    "defer",
    "async",
    "autofocus",
    "readonly",
    "multiple",
    "selected",
    "open",
    "controls",
    "autoplay",
    "loop",
    "muted",
    "novalidate",
    "formnovalidate",
    "reversed",
    "inert",
    "nomodule",
    "playsinline",
    "default",
    "ismap",
    "allowfullscreen",
    "download",
];

/// What each element takes beyond the global ones.
const ELEMENT_ATTRIBUTES: &[(&str, &[&str])] = &[
    (
        "a",
        &[
            "href",
            "target",
            "rel",
            "download",
            "hreflang",
            "type",
            "referrerpolicy",
        ],
    ),
    (
        "area",
        &[
            "alt", "coords", "shape", "href", "target", "rel", "download",
        ],
    ),
    (
        "audio",
        &[
            "src",
            "controls",
            "autoplay",
            "loop",
            "muted",
            "preload",
            "crossorigin",
        ],
    ),
    ("base", &["href", "target"]),
    ("blockquote", &["cite"]),
    (
        "button",
        &[
            "type",
            "disabled",
            "name",
            "value",
            "form",
            "formaction",
            "formmethod",
            "formnovalidate",
            "popovertarget",
        ],
    ),
    ("canvas", &["width", "height"]),
    ("col", &["span"]),
    ("colgroup", &["span"]),
    ("data", &["value"]),
    ("del", &["cite", "datetime"]),
    ("details", &["open", "name"]),
    ("dialog", &["open"]),
    ("embed", &["src", "type", "width", "height"]),
    ("fieldset", &["disabled", "name", "form"]),
    (
        "form",
        &[
            "action",
            "method",
            "enctype",
            "target",
            "novalidate",
            "autocomplete",
            "name",
            "rel",
        ],
    ),
    (
        "iframe",
        &[
            "src",
            "srcdoc",
            "name",
            "width",
            "height",
            "allow",
            "allowfullscreen",
            "loading",
            "sandbox",
            "referrerpolicy",
        ],
    ),
    (
        "img",
        &[
            "src",
            "alt",
            "width",
            "height",
            "loading",
            "srcset",
            "sizes",
            "decoding",
            "crossorigin",
            "referrerpolicy",
            "usemap",
            "ismap",
            "fetchpriority",
        ],
    ),
    (
        "input",
        &[
            "type",
            "name",
            "value",
            "placeholder",
            "required",
            "disabled",
            "checked",
            "min",
            "max",
            "step",
            "pattern",
            "autocomplete",
            "readonly",
            "multiple",
            "accept",
            "minlength",
            "maxlength",
            "list",
            "size",
            "form",
        ],
    ),
    ("ins", &["cite", "datetime"]),
    ("label", &["for"]),
    ("li", &["value"]),
    (
        "link",
        &[
            "rel",
            "href",
            "type",
            "media",
            "as",
            "crossorigin",
            "integrity",
            "sizes",
            "hreflang",
            "referrerpolicy",
            "fetchpriority",
        ],
    ),
    ("map", &["name"]),
    (
        "meta",
        &["name", "content", "charset", "http-equiv", "property"],
    ),
    ("meter", &["value", "min", "max", "low", "high", "optimum"]),
    ("object", &["data", "type", "name", "width", "height"]),
    ("ol", &["reversed", "start", "type"]),
    ("optgroup", &["label", "disabled"]),
    ("option", &["value", "selected", "disabled", "label"]),
    ("output", &["for", "name", "form"]),
    ("progress", &["value", "max"]),
    ("q", &["cite"]),
    (
        "script",
        &[
            "src",
            "type",
            "defer",
            "async",
            "crossorigin",
            "integrity",
            "nomodule",
            "referrerpolicy",
        ],
    ),
    (
        "select",
        &[
            "name",
            "required",
            "disabled",
            "multiple",
            "size",
            "autocomplete",
            "form",
        ],
    ),
    ("slot", &["name"]),
    (
        "source",
        &["src", "srcset", "type", "media", "sizes", "width", "height"],
    ),
    ("style", &["media"]),
    ("td", &["colspan", "rowspan", "headers"]),
    (
        "textarea",
        &[
            "name",
            "placeholder",
            "required",
            "disabled",
            "readonly",
            "rows",
            "cols",
            "minlength",
            "maxlength",
            "wrap",
            "autocomplete",
            "form",
        ],
    ),
    ("th", &["colspan", "rowspan", "headers", "scope", "abbr"]),
    ("time", &["datetime"]),
    ("track", &["src", "kind", "srclang", "label", "default"]),
    (
        "video",
        &[
            "src",
            "poster",
            "width",
            "height",
            "controls",
            "autoplay",
            "loop",
            "muted",
            "preload",
            "playsinline",
            "crossorigin",
        ],
    ),
];

const INPUT_TYPES: &[&str] = &[
    "text",
    "password",
    "email",
    "number",
    "checkbox",
    "radio",
    "file",
    "submit",
    "button",
    "reset",
    "hidden",
    "date",
    "time",
    "datetime-local",
    "month",
    "week",
    "color",
    "range",
    "search",
    "tel",
    "url",
    "image",
];
const BUTTON_TYPES: &[&str] = &["button", "submit", "reset"];
const LINK_RELS: &[&str] = &[
    "stylesheet",
    "icon",
    "preload",
    "preconnect",
    "prefetch",
    "modulepreload",
    "dns-prefetch",
    "manifest",
    "canonical",
    "alternate",
    "apple-touch-icon",
    "author",
    "license",
];
const ANCHOR_RELS: &[&str] = &[
    "noopener",
    "noreferrer",
    "nofollow",
    "external",
    "alternate",
    "author",
    "bookmark",
    "help",
    "license",
    "next",
    "prev",
    "search",
    "tag",
];
const TARGETS: &[&str] = &["_blank", "_self", "_parent", "_top"];
const METHODS: &[&str] = &["get", "post", "dialog"];
const LOADINGS: &[&str] = &["lazy", "eager"];

const PROPERTIES: &[&str] = &[
    "accent-color",
    "align-content",
    "align-items",
    "align-self",
    "animation",
    "animation-delay",
    "animation-direction",
    "animation-duration",
    "animation-fill-mode",
    "animation-iteration-count",
    "animation-name",
    "animation-timing-function",
    "appearance",
    "aspect-ratio",
    "backdrop-filter",
    "background",
    "background-attachment",
    "background-clip",
    "background-color",
    "background-image",
    "background-position",
    "background-repeat",
    "background-size",
    "border",
    "border-bottom",
    "border-bottom-left-radius",
    "border-bottom-right-radius",
    "border-collapse",
    "border-color",
    "border-left",
    "border-radius",
    "border-right",
    "border-spacing",
    "border-style",
    "border-top",
    "border-top-left-radius",
    "border-top-right-radius",
    "border-width",
    "bottom",
    "box-shadow",
    "box-sizing",
    "caret-color",
    "clip-path",
    "color",
    "color-scheme",
    "column-gap",
    "columns",
    "container",
    "container-type",
    "content",
    "cursor",
    "display",
    "fill",
    "filter",
    "flex",
    "flex-basis",
    "flex-direction",
    "flex-flow",
    "flex-grow",
    "flex-shrink",
    "flex-wrap",
    "float",
    "font",
    "font-family",
    "font-size",
    "font-style",
    "font-variant",
    "font-weight",
    "gap",
    "grid",
    "grid-area",
    "grid-auto-columns",
    "grid-auto-flow",
    "grid-auto-rows",
    "grid-column",
    "grid-row",
    "grid-template",
    "grid-template-areas",
    "grid-template-columns",
    "grid-template-rows",
    "height",
    "inset",
    "isolation",
    "justify-content",
    "justify-items",
    "justify-self",
    "left",
    "letter-spacing",
    "line-height",
    "list-style",
    "list-style-type",
    "margin",
    "margin-block",
    "margin-bottom",
    "margin-inline",
    "margin-left",
    "margin-right",
    "margin-top",
    "max-height",
    "max-width",
    "min-height",
    "min-width",
    "mix-blend-mode",
    "object-fit",
    "object-position",
    "opacity",
    "order",
    "outline",
    "outline-color",
    "outline-offset",
    "outline-style",
    "outline-width",
    "overflow",
    "overflow-wrap",
    "overflow-x",
    "overflow-y",
    "overscroll-behavior",
    "padding",
    "padding-block",
    "padding-bottom",
    "padding-inline",
    "padding-left",
    "padding-right",
    "padding-top",
    "place-content",
    "place-items",
    "place-self",
    "pointer-events",
    "position",
    "resize",
    "right",
    "rotate",
    "row-gap",
    "scale",
    "scroll-behavior",
    "scroll-margin",
    "scroll-padding",
    "scroll-snap-align",
    "scroll-snap-type",
    "stroke",
    "stroke-width",
    "tab-size",
    "table-layout",
    "text-align",
    "text-decoration",
    "text-indent",
    "text-overflow",
    "text-shadow",
    "text-transform",
    "text-wrap",
    "top",
    "touch-action",
    "transform",
    "transform-origin",
    "transition",
    "transition-delay",
    "transition-duration",
    "transition-property",
    "transition-timing-function",
    "translate",
    "user-select",
    "vertical-align",
    "visibility",
    "white-space",
    "width",
    "will-change",
    "word-break",
    "z-index",
];

/// The properties that take one of a set of keywords, and the set.
const PROPERTY_VALUES: &[(&str, &[&str])] = &[
    (
        "display",
        &[
            "block",
            "inline",
            "inline-block",
            "flex",
            "inline-flex",
            "grid",
            "inline-grid",
            "contents",
            "table",
            "table-row",
            "table-cell",
            "list-item",
            "flow-root",
            "none",
        ],
    ),
    (
        "position",
        &["static", "relative", "absolute", "fixed", "sticky"],
    ),
    (
        "flex-direction",
        &["row", "row-reverse", "column", "column-reverse"],
    ),
    (
        "justify-content",
        &[
            "flex-start",
            "flex-end",
            "center",
            "space-between",
            "space-around",
            "space-evenly",
            "start",
            "end",
            "stretch",
        ],
    ),
    (
        "align-items",
        &[
            "stretch",
            "flex-start",
            "flex-end",
            "center",
            "baseline",
            "start",
            "end",
        ],
    ),
    ("flex-wrap", &["nowrap", "wrap", "wrap-reverse"]),
    ("overflow", &["visible", "hidden", "clip", "scroll", "auto"]),
    (
        "text-align",
        &["left", "right", "center", "justify", "start", "end"],
    ),
    (
        "cursor",
        &[
            "auto",
            "default",
            "pointer",
            "text",
            "move",
            "grab",
            "grabbing",
            "not-allowed",
            "wait",
            "progress",
            "help",
            "crosshair",
            "zoom-in",
            "zoom-out",
            "col-resize",
            "row-resize",
            "ew-resize",
            "ns-resize",
            "none",
        ],
    ),
    ("box-sizing", &["border-box", "content-box"]),
    ("visibility", &["visible", "hidden", "collapse"]),
    (
        "white-space",
        &[
            "normal",
            "nowrap",
            "pre",
            "pre-wrap",
            "pre-line",
            "break-spaces",
        ],
    ),
    (
        "font-weight",
        &[
            "normal", "bold", "bolder", "lighter", "100", "200", "300", "400", "500", "600", "700",
            "800", "900",
        ],
    ),
    ("font-style", &["normal", "italic", "oblique"]),
    (
        "text-decoration",
        &[
            "none",
            "underline",
            "overline",
            "line-through",
            "solid",
            "double",
            "dotted",
            "dashed",
            "wavy",
        ],
    ),
    (
        "border-style",
        &[
            "none", "solid", "dashed", "dotted", "double", "groove", "ridge", "inset", "outset",
            "hidden",
        ],
    ),
    ("pointer-events", &["auto", "none"]),
    (
        "object-fit",
        &["fill", "contain", "cover", "none", "scale-down"],
    ),
];

/// At-rules whose braces hold rules, not declarations.
const RULE_BLOCKS: &[&str] = &[
    "@media",
    "@supports",
    "@container",
    "@layer",
    "@keyframes",
    "@scope",
    "@document",
];

/// What the element `element` takes besides the global attributes.
pub fn element_attributes(element: &str) -> &'static [&'static str] {
    ELEMENT_ATTRIBUTES
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(element))
        .map_or(&[], |(_, attributes)| *attributes)
}

/// The values `attribute` on `element` chooses from, for the few that
/// choose from a set.
pub fn attribute_values(element: &str, attribute: &str) -> Option<&'static [&'static str]> {
    let is = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    if is(attribute, "type") {
        return if is(element, "input") {
            Some(INPUT_TYPES)
        } else if is(element, "button") {
            Some(BUTTON_TYPES)
        } else {
            None
        };
    }
    if is(attribute, "rel") {
        return Some(if is(element, "link") {
            LINK_RELS
        } else {
            ANCHOR_RELS
        });
    }
    [
        ("target", TARGETS),
        ("method", METHODS),
        ("loading", LOADINGS),
    ]
    .into_iter()
    .find(|(name, _)| is(attribute, name))
    .map(|(_, values)| values)
}

/// The keywords `property` chooses from, when it is one that does.
pub fn property_values(property: &str) -> Option<&'static [&'static str]> {
    PROPERTY_VALUES
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(property))
        .map(|(_, values)| *values)
}

/// What an accepted attribute types: `name=""` for one that takes a value,
/// the bare name for a boolean one or the start of a family.
fn attribute_insert(name: &str) -> String {
    if name.ends_with('-') || BOOLEAN_ATTRIBUTES.contains(&name) {
        name.to_owned()
    } else {
        format!("{name}=\"\"")
    }
}

/// Which list applies at the caret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context<'a> {
    /// The name of a tag, after its `<`.
    Element,
    /// An attribute's name, inside the opening tag of `element`.
    Attribute { element: &'a str },
    /// One of `values`, in the quotes of `attribute`.
    AttributeValue {
        attribute: &'a str,
        values: &'static [&'static str],
    },
    /// A property's name, where a declaration starts.
    Property,
    /// One of `values`, after `property:`.
    PropertyValue {
        property: &'a str,
        values: &'static [&'static str],
    },
}

/// A place a list applies, and what is typed of the name so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position<'a> {
    pub context: Context<'a>,
    pub prefix: &'a str,
}

impl Position<'_> {
    /// Whether the list is worth showing before a letter is typed: after a
    /// `<`, a space in a tag, an opening quote or a `property:`. Not at
    /// the start of every line in a rule.
    pub fn opens_empty(&self) -> bool {
        !matches!(self.context, Context::Property)
    }
}

fn is_property_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-'
}

/// Where the end of the stylesheet text `before` is: at a declaration's
/// start inside a rule, or after the colon of a property with keywords.
fn css_position(before: &str) -> Option<Position<'_>> {
    if before
        .rfind("/*")
        .is_some_and(|open| !before[open + 2..].contains("*/"))
    {
        return None;
    }
    // The brace still open here. None: selectors, where nothing is listed.
    let mut depth = 0usize;
    let mut open = None;
    for (at, c) in before.char_indices().rev() {
        match c {
            '}' => depth += 1,
            '{' if depth == 0 => {
                open = Some(at);
                break;
            }
            '{' => depth -= 1,
            _ => {}
        }
    }
    let open = open?;
    let head = &before[..open];
    let header = head[head.rfind(['{', '}', ';']).map_or(0, |at| at + 1)..].trim_start();
    if RULE_BLOCKS.iter().any(|rule| header.starts_with(rule)) {
        return None;
    }
    let body = &before[open + 1..];
    let declaration = &body[body.rfind(['}', ';']).map_or(0, |at| at + 1)..];
    // Inside a string: a url, a font's name, generated content.
    if declaration.matches(['"', '\'']).count() % 2 == 1 {
        return None;
    }
    let Some((name, value)) = declaration.split_once(':') else {
        let prefix = declaration.trim_start();
        return prefix.chars().all(is_property_char).then_some(Position {
            context: Context::Property,
            prefix,
        });
    };
    let property = name.trim();
    let values = property_values(property)?;
    let typed: usize = value
        .chars()
        .rev()
        .take_while(|c| is_property_char(*c))
        .map(char::len_utf8)
        .sum();
    let (head, prefix) = value.split_at(value.len() - typed);
    (head.is_empty() || head.ends_with(char::is_whitespace)).then_some(Position {
        context: Context::PropertyValue { property, values },
        prefix,
    })
}

/// Which list applies at the end of `before`, the text up to the caret
/// in a `language` document. None for every language but HTML and CSS,
/// and in those wherever no list applies: text between tags, comments,
/// scripts, selectors, values nothing is known about.
pub fn position(language: Language, before: &str) -> Option<Position<'_>> {
    match language {
        Language::Css => css_position(before),
        Language::Html => match markup::spot(before)? {
            Spot::Name { typed } => Some(Position {
                context: Context::Element,
                prefix: typed,
            }),
            Spot::Attribute { tag, typed } => Some(Position {
                context: Context::Attribute { element: tag },
                prefix: typed,
            }),
            Spot::Value {
                tag,
                attribute,
                typed,
            } => Some(Position {
                context: Context::AttributeValue {
                    attribute,
                    values: attribute_values(tag, attribute)?,
                },
                prefix: typed,
            }),
            Spot::Style { from } => css_position(&before[from..]),
        },
        _ => None,
    }
}

/// Everything the list at `position` holds; ranking filters it by what
/// is typed.
pub fn candidates(position: &Position) -> Vec<Candidate> {
    let entry = |label: &str, insert: String, why: String| Candidate {
        label: label.to_owned(),
        insert,
        source: Source::Dictionary,
        why,
        weight: WEIGHT,
        server: None,
    };
    match position.context {
        Context::Element => ELEMENTS
            .iter()
            .map(|name| {
                let mut element = entry(name, (*name).to_owned(), "HTML element".to_owned());
                if EVERYDAY_ELEMENTS.contains(name) {
                    element.weight = WEIGHT_EVERYDAY;
                }
                element
            })
            .collect(),
        Context::Attribute { element } => {
            let own = element_attributes(element);
            let lower = element.to_ascii_lowercase();
            own.iter()
                .map(|name| (name, format!("attribute of <{lower}>")))
                .chain(
                    GLOBAL_ATTRIBUTES
                        .iter()
                        .filter(|name| !own.contains(*name))
                        .map(|name| (name, "HTML attribute".to_owned())),
                )
                .map(|(name, why)| entry(name, attribute_insert(name), why))
                .collect()
        }
        Context::AttributeValue { attribute, values } => values
            .iter()
            .map(|value| entry(value, (*value).to_owned(), format!("value of {attribute}")))
            .collect(),
        Context::Property => PROPERTIES
            .iter()
            .map(|name| entry(name, format!("{name}: "), "CSS property".to_owned()))
            .collect(),
        Context::PropertyValue { property, values } => values
            .iter()
            .map(|value| entry(value, (*value).to_owned(), format!("value of {property}")))
            .collect(),
    }
}

/// The text up to `caret`, as far back as [`REACH`].
fn text_before(rope: &Rope, caret: usize) -> String {
    rope.slice_to_string(caret.saturating_sub(REACH)..caret)
}

/// For the window, when a list applies at `caret`: how many bytes of the
/// name are typed, and whether the list opens before any are.
pub fn typed_at(language: Language, rope: &Rope, caret: usize) -> Option<(usize, bool)> {
    if !matches!(language, Language::Html | Language::Css) {
        return None;
    }
    let before = text_before(rope, caret);
    let position = position(language, &before)?;
    Some((position.prefix.len(), position.opens_empty()))
}

/// For the worker: what the list at `caret` holds, in a file with this
/// `extension`. Empty where no list applies.
pub fn candidates_at(extension: &str, rope: &Rope, caret: usize) -> Vec<Candidate> {
    let Some(language) = Language::from_extension(extension)
        .filter(|language| matches!(language, Language::Html | Language::Css))
    else {
        return Vec::new();
    };
    let before = text_before(rope, caret);
    position(language, &before).map_or_else(Vec::new, |position| candidates(&position))
}

/// What accepting `candidate` types when `next` is the character after
/// the caret, and how many bytes back from its end the caret then goes.
///
/// An attribute's `=""` leaves the caret between the quotes. Where the
/// `=` or the `:` is already there, a name with its value being renamed,
/// only the name is typed.
pub fn accepted(candidate: &Candidate, next: Option<char>) -> (&str, usize) {
    let tail = candidate
        .insert
        .strip_prefix(candidate.label.as_str())
        .unwrap_or("");
    if tail.chars().next().is_some_and(|c| Some(c) == next) {
        return (&candidate.label, 0);
    }
    (&candidate.insert, usize::from(tail.ends_with("\"\"")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn html(before: &str) -> Option<Position<'_>> {
        position(Language::Html, before)
    }

    fn css(before: &str) -> Option<Position<'_>> {
        position(Language::Css, before)
    }

    /// The labels offered at the end of `before`, and what each inserts.
    fn offered(language: Language, before: &str) -> Vec<(String, String)> {
        position(language, before)
            .map(|p| candidates(&p))
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.label, c.insert))
            .collect()
    }

    fn inserts(language: Language, before: &str, label: &str) -> Option<String> {
        offered(language, before)
            .into_iter()
            .find(|(l, _)| l == label)
            .map(|(_, insert)| insert)
    }

    #[test]
    fn an_element_is_offered_right_after_the_bracket() {
        for (before, prefix) in [("<", ""), ("<b", "b"), ("<p>one</p>\n  <bu", "bu")] {
            let at = html(before).unwrap();
            assert_eq!((at.context, at.prefix), (Context::Element, prefix));
            assert!(at.opens_empty());
        }
        let names = offered(Language::Html, "<");
        assert_eq!(names.len(), ELEMENTS.len());
        assert_eq!(
            inserts(Language::Html, "<bu", "button").as_deref(),
            Some("button"),
            "the name only: the `>` typed after it brings the one closing tag"
        );
    }

    #[test]
    fn the_elements_pages_are_made_of_lead_the_rare_ones() {
        let at = html("<b").unwrap();
        let ranked = crate::complete::rank(at.prefix, candidates(&at), &[], 5);
        let labels: Vec<&str> = ranked.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["br", "body", "button", "bdi", "bdo"]);
        assert!(EVERYDAY_ELEMENTS.iter().all(|e| ELEMENTS.contains(e)));
    }

    #[test]
    fn an_attribute_is_offered_after_a_space_in_the_tag() {
        let at = html("<a ").unwrap();
        assert_eq!(
            (at.context, at.prefix),
            (Context::Attribute { element: "a" }, "")
        );
        assert!(at.opens_empty());
        let at = html("<INPUT type=\"text\"\n  aria-la").unwrap();
        assert_eq!(
            (at.context, at.prefix),
            (Context::Attribute { element: "INPUT" }, "aria-la")
        );
        let labels = |before: &str| -> Vec<String> {
            offered(Language::Html, before)
                .into_iter()
                .map(|(l, _)| l)
                .collect()
        };
        let anchor = labels("<a ");
        assert_eq!(&anchor[..4], ["href", "target", "rel", "download"]);
        assert!(anchor.iter().any(|l| l == "class"));
        assert!(!anchor.iter().any(|l| l == "placeholder"));
        assert!(labels("<input ").iter().any(|l| l == "placeholder"));
        // An element with nothing of its own still has the global ones.
        assert_eq!(labels("<my-card ").len(), GLOBAL_ATTRIBUTES.len());
        // One entry per name, whichever list it came from.
        for (element, _) in ELEMENT_ATTRIBUTES {
            let all = labels(&format!("<{element} "));
            let unique: std::collections::HashSet<&String> = all.iter().collect();
            assert_eq!(unique.len(), all.len(), "{element}");
        }
    }

    #[test]
    fn an_attribute_brings_its_quotes_unless_it_is_boolean() {
        let insert = |label| inserts(Language::Html, "<input ", label).unwrap();
        assert_eq!(insert("class"), "class=\"\"");
        assert_eq!(insert("placeholder"), "placeholder=\"\"");
        assert_eq!(insert("type"), "type=\"\"");
        for boolean in ["disabled", "required", "checked", "hidden"] {
            assert_eq!(insert(boolean), boolean);
        }
        let script = |label| inserts(Language::Html, "<script ", label).unwrap();
        assert_eq!(
            (script("defer"), script("async")),
            ("defer".into(), "async".into())
        );
        assert_eq!(
            insert("data-"),
            "data-",
            "a family is completed to its dash"
        );
    }

    #[test]
    fn a_value_is_offered_only_for_the_listed_attributes() {
        let at = html("<input type=\"").unwrap();
        assert_eq!(at.prefix, "");
        assert!(at.opens_empty());
        assert!(matches!(
            at.context,
            Context::AttributeValue {
                attribute: "type",
                ..
            }
        ));
        let values = |before: &str| -> Vec<String> {
            offered(Language::Html, before)
                .into_iter()
                .map(|(l, _)| l)
                .collect()
        };
        assert!(values("<input type=\"che").contains(&"checkbox".to_owned()));
        assert_eq!(values("<button type='"), ["button", "submit", "reset"]);
        assert!(values("<a rel=\"noopener no").contains(&"noreferrer".to_owned()));
        assert_eq!(html("<a rel=\"noopener no").unwrap().prefix, "no");
        assert!(values("<link rel=\"").contains(&"stylesheet".to_owned()));
        assert_eq!(values("<a target=\"_b")[0], "_blank");
        assert_eq!(html("<a target=\"_b").unwrap().prefix, "_b");
        assert_eq!(values("<form method=\""), ["get", "post", "dialog"]);
        assert_eq!(values("<img loading=\""), ["lazy", "eager"]);
        // A type that is not an input's or a button's, and values nothing
        // is known about.
        assert_eq!(html("<script type=\""), None);
        assert_eq!(html("<div class=\"ro"), None);
        assert_eq!(html("<a href=\"no"), None);
        assert_eq!(html("<input placeholder=\"type"), None);
    }

    #[test]
    fn nothing_is_offered_outside_a_tag() {
        assert_eq!(html("<p>some te"), None, "text between tags");
        assert_eq!(html("plain"), None);
        assert_eq!(html("<main>\n  "), None);
        assert_eq!(html("<!-- <bu"), None, "inside a comment");
        assert_eq!(html("<!-- note\n<div cl"), None);
        assert_eq!(html("</bu"), None, "a closing tag is ended by its `/`");
        assert_eq!(html("<script>if (a <b"), None);
        assert_eq!(html("<button on:click={se"), None);
        assert_eq!(html("<a href="), None);
    }

    #[test]
    fn other_languages_get_nothing() {
        for language in [Language::Rust, Language::TypeScript, Language::Tsx] {
            for before in [
                "<",
                "<bu",
                "<a ",
                "<input type=\"",
                "a {\n  dis",
                "a { display: ",
            ] {
                assert_eq!(position(language, before), None, "{language:?} {before:?}");
            }
        }
        let rope = Rope::from_text("<bu");
        assert!(candidates_at("rs", &rope, 3).is_empty());
        assert!(candidates_at("ts", &rope, 3).is_empty());
        assert!(candidates_at("", &rope, 3).is_empty());
        assert_eq!(typed_at(Language::Rust, &rope, 3), None);
        assert_eq!(typed_at(Language::Html, &rope, 3), Some((2, true)));
        for extension in ["html", "svelte", "vue"] {
            assert!(
                candidates_at(extension, &rope, 3)
                    .iter()
                    .any(|c| c.label == "button" && c.source == Source::Dictionary)
            );
        }
    }

    #[test]
    fn a_property_is_offered_where_a_declaration_starts() {
        for (before, prefix) in [
            ("a {\n  dis", "dis"),
            ("a { color: red; flex-d", "flex-d"),
            ("a {\n  color: red;\n  ", ""),
            ("@media (min-width: 40em) {\n  a { b { c: d } pos", "pos"),
            ("@font-face {\n  font-f", "font-f"),
        ] {
            let at = css(before).unwrap();
            assert_eq!(
                (at.context, at.prefix),
                (Context::Property, prefix),
                "{before:?}"
            );
        }
        assert!(
            !css("a {\n  ").unwrap().opens_empty(),
            "not at the start of every line in a rule"
        );
        assert_eq!(
            inserts(Language::Css, "a {\n  dis", "display").as_deref(),
            Some("display: ")
        );
        // Selectors, a comment, a block of rules, a string.
        assert_eq!(css("dis"), None);
        assert_eq!(css("a:ho"), None);
        assert_eq!(css("a { color: red }\nbo"), None);
        assert_eq!(css("a {\n  /* dis"), None);
        assert_eq!(css("@media (min-width: 40em) {\n  dis"), None);
        assert_eq!(css("a { content: \"dis"), None);
        assert_eq!(css("a { b c"), None);
    }

    #[test]
    fn a_keyword_is_offered_after_a_property_that_takes_one() {
        let at = css("a {\n  display: ").unwrap();
        assert_eq!(at.prefix, "");
        assert!(at.opens_empty());
        assert!(matches!(
            at.context,
            Context::PropertyValue {
                property: "display",
                ..
            }
        ));
        let values = |before: &str| -> Vec<String> {
            offered(Language::Css, before)
                .into_iter()
                .map(|(l, _)| l)
                .collect()
        };
        assert!(values("a { display:").contains(&"flex".to_owned()));
        assert_eq!(css("a { display: inline-f").unwrap().prefix, "inline-f");
        assert_eq!(
            values("a { color: red; box-sizing: b"),
            ["border-box", "content-box"]
        );
        assert_eq!(
            css("a { text-decoration: underline do").unwrap().prefix,
            "do"
        );
        for property in [
            "display",
            "position",
            "flex-direction",
            "justify-content",
            "align-items",
            "flex-wrap",
            "overflow",
            "text-align",
            "cursor",
            "box-sizing",
            "visibility",
            "white-space",
            "font-weight",
            "font-style",
            "text-decoration",
            "border-style",
            "pointer-events",
            "object-fit",
        ] {
            assert!(property_values(property).is_some(), "{property}");
            assert!(PROPERTIES.contains(&property), "{property}");
        }
        // A property with no keywords here, and the middle of a function.
        assert_eq!(css("a { color: re"), None);
        assert_eq!(css("a { margin: "), None);
        assert_eq!(css("a { display: var(--x"), None);
    }

    #[test]
    fn a_style_element_is_a_stylesheet() {
        let before = "<head>\n<style>\n  body {\n    disp";
        let at = html(before).unwrap();
        assert_eq!((at.context, at.prefix), (Context::Property, "disp"));
        assert!(matches!(
            html("<style>\n  p { position: st").unwrap().context,
            Context::PropertyValue {
                property: "position",
                ..
            }
        ));
        // Selectors in it are not tags, and after it the page goes on.
        assert_eq!(html("<style>\n  bo"), None);
        assert_eq!(
            html("<style>p { }</style>\n<bu").unwrap().context,
            Context::Element
        );
    }

    #[test]
    fn accepting_types_the_name_and_what_follows_it() {
        let pick = |language, before: &str, label: &str| {
            let at = position(language, before).unwrap();
            candidates(&at)
                .into_iter()
                .find(|c| c.label == label)
                .unwrap()
        };
        let class = pick(Language::Html, "<p cl", "class");
        assert_eq!(accepted(&class, None), ("class=\"\"", 1));
        assert_eq!(accepted(&class, Some('>')), ("class=\"\"", 1));
        assert_eq!(
            accepted(&class, Some('=')),
            ("class", 0),
            "the value is already there"
        );
        let disabled = pick(Language::Html, "<button dis", "disabled");
        assert_eq!(accepted(&disabled, None), ("disabled", 0));
        let button = pick(Language::Html, "<bu", "button");
        assert_eq!(accepted(&button, None), ("button", 0));
        let submit = pick(Language::Html, "<button type=\"s", "submit");
        assert_eq!(accepted(&submit, Some('"')), ("submit", 0));
        let display = pick(Language::Css, "a { dis", "display");
        assert_eq!(accepted(&display, None), ("display: ", 0));
        assert_eq!(accepted(&display, Some(':')), ("display", 0));
        let flex = pick(Language::Css, "a { display: fl", "flex");
        assert_eq!(accepted(&flex, Some(';')), ("flex", 0));
    }

    #[test]
    fn the_lists_have_no_duplicates() {
        for list in [ELEMENTS, GLOBAL_ATTRIBUTES, BOOLEAN_ATTRIBUTES, PROPERTIES] {
            let mut seen = std::collections::HashSet::new();
            for name in list {
                assert!(seen.insert(name), "{name} is listed twice");
            }
        }
        for (element, _) in ELEMENT_ATTRIBUTES {
            assert!(ELEMENTS.contains(element), "{element}");
        }
    }
}
