pub mod admission;
pub mod dom;
pub mod http;
pub mod sandbox;
pub mod css;
pub mod dom_arena;
pub mod layout;
pub mod render;
pub mod js;

pub fn cmd_computed_style(doc: &dom_arena::DomDocument, node: usize) -> serde_json::Value {
    let styles = layout::compute_styles(doc);
    let style = styles.get(&node).cloned().unwrap_or_default();
    serde_json::json!({
        "display": style.display,
        "visibility": style.visibility,
        "position": style.position,
        "color": style.color,
        "backgroundColor": style.background_color,
        "width": crate::css::length_css(style.width, style.width_percent),
        "height": style.height.map(|value| format!("{value}px")).unwrap_or_else(|| "auto".to_string()),
        "maxWidth": crate::css::length_css(style.max_width, style.max_width_percent),
        "boxSizing": style.box_sizing,
        "fontSize": format!("{}px", style.font_size),
        "padding": format!("{}px {}px {}px {}px", style.padding_top, style.padding_right, style.padding_bottom, style.padding_left),
        "margin": format!("{}px {}px {}px {}px", style.margin_top, style.margin_right, style.margin_bottom, style.margin_left),
        "borderWidth": format!("{}px", style.border_width),
        "borderColor": style.border_color,
    })
}
