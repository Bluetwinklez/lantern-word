// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Equations as MathML (W3C MathML Core / Presentation MathML) via `lantern-math`.

pub use lantern_math::mathml::{NS, UNICODEMATH};

pub fn to_mathml(nodes: &[lantern_word_doc::math::MNode], display: bool, linear: &str) -> String {
    let linear = if linear.is_empty() { lantern_word_doc::math::to_linear(nodes) } else { linear.to_string() };
    linear_to_mathml(&linear, display)
}

pub fn linear_to_mathml(linear: &str, display: bool) -> String {
    let tree = lantern_math::math::parse_linear(linear);
    lantern_math::mathml::to_mathml(&tree, display, linear)
}

pub fn parse(html_or_math: &str) -> Option<Vec<lantern_word_doc::math::MNode>> {
    let ml = lantern_math::mathml::parse(html_or_math)?;
    let tree = lantern_math::mathml::to_tree(&ml);
    let linear = lantern_math::math::to_linear(&tree);
    Some(lantern_word_doc::math::parse_linear(&linear))
}
