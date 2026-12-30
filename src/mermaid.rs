//! Mermaid diagrams rendered to terminal text, for ` ```mermaid ` fences in markdown.
//!
//! Backed by [`merman`], the pure-Rust Mermaid renderer (the backend Zed uses): Unicode
//! box-drawing output, bounded input and layout budgets, and a structured-text fallback
//! when a diagram cannot fit the pane width. A `None` - a refusal, an unparseable
//! source, an empty fence - lets the caller draw the raw source as a plain code block,
//! exactly as any unknown language renders today.

/// Render Mermaid `source` as terminal lines, each within `max_width` display cells.
///
/// The layout first tries to compact the diagram to the width; when even the compact
/// projection overflows, merman's structured-text projection (an edge list) takes over,
/// so a `Some` never carries a line the pane would have to wrap.
// AsciiRenderOptions is non_exhaustive, so outside its crate the options can only be
// built by Default and field assignment - the shape clippy's
// field_reassign_with_default dislikes; the fields are public exactly for this.
#[allow(clippy::field_reassign_with_default)]
#[must_use]
pub fn render(source: &str, max_width: usize) -> Option<Vec<String>> {
    let mut request = merman::render::AsciiRequest::default();
    request.viewport = merman::ascii::AsciiViewportPolicy::with_max_width(max_width)
        .overflow(merman::ascii::OverflowPolicy::Fallback)
        .trim(merman::ascii::AsciiTrimPolicy::TrimTrailingSpaces);
    request.options.layout_profile = merman::ascii::AsciiLayoutProfile::Auto;
    let output = merman::Renderer::new()
        .render_ascii_with(source, request, merman::OperationControl::default())
        .ok()?;
    Some(output.as_text().lines().map(str::to_string).collect())
}

#[cfg(test)]
mod tests {
    use super::render;
    use std::fmt::Write as _;
    use unicode_width::UnicodeWidthStr;

    const FLOWCHART: &str = "flowchart TD\n    a[Alpha] --> b{Beta}\n    b -- yes --> c[Gamma]\n";

    #[test]
    fn a_flowchart_renders_box_drawing_within_the_width() {
        let lines = render(FLOWCHART, 40).expect("a flowchart renders");
        assert!(
            lines.iter().any(|l| l.chars().any(|c| "─│┌┐└┘╭╮╰╯".contains(c))),
            "a frame glyph shows up: {lines:?}"
        );
        for line in &lines {
            assert!(line.width() <= 40, "every line fits the width: {line:?}");
        }
    }

    #[test]
    fn sources_that_are_not_mermaid_refuse() {
        assert_eq!(render("", 80), None, "an empty fence refuses");
        assert_eq!(render("   \n  ", 80), None, "a blank fence refuses");
        assert_eq!(render("plain prose", 80), None, "prose refuses");
    }

    #[test]
    fn a_diagram_beyond_the_input_budget_refuses_instead_of_stalling() {
        let mut huge = String::from("flowchart TD\n");
        for i in 0..200_000 {
            let _ = writeln!(huge, "n{i}[x] --> n{i}y[x]");
        }
        assert_eq!(render(&huge, 80), None, "merman's input budget refuses it");
    }
}
