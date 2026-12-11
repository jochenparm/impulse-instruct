//! Keep visual values in the new shell's token module. Inspect Rust expressions:
//! tempo, zoom and other domain numbers remain ordinary numbers.

use std::{fs, path::Path};

use syn::{
    Attribute, Expr, ImplItem, Item, Lit, Member, Meta, Stmt,
    visit::{self, Visit},
};

fn test_only(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("test")
            || (attr.path().is_ident("cfg")
                && attr
                    .parse_args::<syn::Path>()
                    .is_ok_and(|p| p.is_ident("test")))
    })
}

fn fixed_number(expr: &Expr) -> bool {
    match expr {
        Expr::Lit(x) => matches!(x.lit, Lit::Int(_) | Lit::Float(_)),
        Expr::Unary(x) => fixed_number(&x.expr),
        Expr::Paren(x) => fixed_number(&x.expr),
        Expr::Group(x) => fixed_number(&x.expr),
        Expr::Cast(x) => fixed_number(&x.expr),
        Expr::Binary(x) => fixed_number(&x.left) && fixed_number(&x.right),
        Expr::MethodCall(x) if x.method == "into" => fixed_number(&x.receiver),
        _ => false,
    }
}

/// A dimension can be a scalar, a pair, a range, or a conditional size.
fn fixed_dimension(expr: &Expr) -> bool {
    match expr {
        Expr::Array(x) => x.elems.iter().any(fixed_dimension),
        Expr::Tuple(x) => x.elems.iter().any(fixed_dimension),
        Expr::Repeat(x) => fixed_dimension(&x.expr),
        Expr::Range(x) => x.start.iter().chain(&x.end).any(|e| fixed_dimension(e)),
        Expr::Block(x) => {
            matches!(x.block.stmts.last(), Some(Stmt::Expr(e, None)) if fixed_dimension(e))
        }
        Expr::If(x) => {
            matches!(x.then_branch.stmts.last(), Some(Stmt::Expr(e, None)) if fixed_dimension(e))
                || x.else_branch
                    .as_ref()
                    .is_some_and(|(_, e)| fixed_dimension(e))
        }
        Expr::MethodCall(x) if x.method == "into" => fixed_dimension(&x.receiver),
        Expr::Paren(x) => fixed_dimension(&x.expr),
        Expr::MethodCall(x) if matches!(x.method.to_string().as_str(), "min" | "max" | "clamp") => {
            fixed_number(&x.receiver) || x.args.iter().any(fixed_dimension)
        }
        _ => fixed_number(expr),
    }
}

fn visual_name(name: &str) -> bool {
    const VISUAL: &[&str] = &[
        "width",
        "height",
        "size",
        "radius",
        "radii",
        "rounding",
        "padding",
        "inset",
        "margin",
        "spacing",
        "space",
        "gap",
        "gutter",
        "stroke",
        "thickness",
        "diameter",
        "font",
        "color",
        "colour",
        "shadow",
    ];
    name.to_ascii_lowercase()
        .split('_')
        .any(|word| VISUAL.contains(&word))
}

fn visual_field(expr: &Expr) -> bool {
    let Expr::Field(field) = expr else {
        return false;
    };
    matches!(&field.member, Member::Named(name) if visual_name(&name.to_string()))
        || visual_field(&field.base)
}

#[derive(Default)]
struct Guard {
    violations: Vec<String>,
}

impl Guard {
    fn named_value(&mut self, name: &syn::Ident, value: &Expr) {
        let name = name.to_string();
        if visual_name(&name) {
            self.check(&name, value);
        }
    }

    fn check(&mut self, place: &str, value: &Expr) {
        if fixed_dimension(value) {
            self.violations
                .push(format!("literal dimension in {place}"));
        }
    }
}

impl<'ast> Visit<'ast> for Guard {
    fn visit_item(&mut self, item: &'ast Item) {
        let attrs = match item {
            Item::Mod(x) => &x.attrs,
            Item::Fn(x) => &x.attrs,
            Item::Impl(x) => &x.attrs,
            Item::Const(x) => &x.attrs,
            Item::Static(x) => &x.attrs,
            Item::Trait(x) => &x.attrs,
            _ => return visit::visit_item(self, item),
        };
        if test_only(attrs) {
            return;
        }
        match item {
            Item::Const(x) => self.named_value(&x.ident, &x.expr),
            Item::Static(x) => self.named_value(&x.ident, &x.expr),
            _ => {}
        }
        visit::visit_item(self, item);
    }

    fn visit_impl_item(&mut self, item: &'ast ImplItem) {
        let attrs = match item {
            ImplItem::Fn(x) => &x.attrs,
            ImplItem::Const(x) => &x.attrs,
            _ => return visit::visit_impl_item(self, item),
        };
        if !test_only(attrs) {
            if let ImplItem::Const(x) = item {
                self.named_value(&x.ident, &x.expr);
            }
            visit::visit_impl_item(self, item);
        }
    }

    fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
        let mut path = expr.path.segments.iter().rev();
        if let (Some(member), Some(ty)) = (path.next(), path.next())
            && matches!(
                ty.ident.to_string().as_str(),
                "Color32" | "Rgba" | "Hsva" | "HsvaGamma"
            )
        {
            self.violations
                .push(format!("direct color {}::{}", ty.ident, member.ident));
        }
        visit::visit_expr_path(self, expr);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if let Some(name) = mac.path.segments.last()
            && matches!(name.ident.to_string().as_str(), "hex_color" | "color32")
        {
            self.violations
                .push(format!("direct color {}!", name.ident));
        }
        visit::visit_macro(self, mac);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let Expr::Path(func) = call.func.as_ref() {
            let mut path = func.path.segments.iter().rev().map(|s| s.ident.to_string());
            let name = path.next().unwrap();
            let ty = path.next().unwrap_or_default();
            if name == "vec2"
                || matches!(
                    (ty.as_str(), name.as_str()),
                    ("Vec2", "new" | "splat")
                        | ("Margin" | "MarginF32", "same" | "symmetric")
                        | ("CornerRadius" | "CornerRadiusF32" | "Rounding", "same")
                )
            {
                for arg in &call.args {
                    self.check(&name, arg);
                }
            } else if ty == "Shape"
                && matches!(
                    name.as_str(),
                    "circle_filled" | "circle_stroke" | "rect_filled" | "rect_stroke"
                )
                && let Some(radius) = call.args.get(1)
            {
                self.check(&format!("Shape::{name}"), radius);
            } else if matches!(
                (ty.as_str(), name.as_str()),
                ("FontId", "new" | "proportional" | "monospace") | ("Stroke" | "PathStroke", "new")
            ) && let Some(arg) = call.args.first()
            {
                self.check(&format!("{ty}::{name}"), arg);
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let name = call.method.to_string();
        let index = match name.as_str() {
            "rect" | "rect_filled" | "rect_stroke" | "circle" | "circle_filled"
            | "circle_stroke" | "line_segment" => Some(1),
            "add_sized" | "allocate_at_least" | "allocate_response" | "shrink" | "expand"
            | "shrink2" | "expand2" => Some(0),
            _ if visual_name(&name) => Some(0),
            _ => None,
        };
        if let Some(arg) = index.and_then(|i| call.args.get(i)) {
            self.check(&name, arg);
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_assign(&mut self, expr: &'ast syn::ExprAssign) {
        if visual_field(&expr.left) {
            self.check("style field assignment", &expr.right);
        }
        visit::visit_expr_assign(self, expr);
    }

    fn visit_expr_struct(&mut self, expr: &'ast syn::ExprStruct) {
        let ty = &expr.path.segments.last().unwrap().ident;
        let dimensions = matches!(
            ty.to_string().as_str(),
            "CornerRadius" | "CornerRadiusF32" | "Margin" | "MarginF32" | "Shadow" | "Stroke"
        );
        for field in &expr.fields {
            if let Member::Named(name) = &field.member {
                if dimensions {
                    self.check(&format!("{ty}.{name}"), &field.expr);
                } else {
                    self.named_value(name, &field.expr);
                }
            }
        }
        visit::visit_expr_struct(self, expr);
    }
}

/// Follow the module tree so external modules gated by cfg(test) stay outside
/// the production scan as well. Only the canonical tokens.rs is exempt.
fn scan(path: &Path, module_dir: &Path, tokens: &Path, violations: &mut Vec<String>) {
    if path == tokens {
        return;
    }
    let source = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let file = syn::parse_file(&source).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    if test_only(&file.attrs) {
        return;
    }
    let mut guard = Guard::default();
    guard.visit_file(&file);
    violations.extend(
        guard
            .violations
            .into_iter()
            .map(|s| format!("{}: {s}", path.display())),
    );
    scan_modules(&file.items, module_dir, tokens, violations);
}

fn scan_modules(items: &[Item], dir: &Path, tokens: &Path, violations: &mut Vec<String>) {
    for item in items {
        let Item::Mod(module) = item else { continue };
        if test_only(&module.attrs) {
            continue;
        }
        let child = dir.join(module.ident.to_string());
        if let Some((_, items)) = &module.content {
            scan_modules(items, &child, tokens, violations);
        } else {
            let explicit = module.attrs.iter().find_map(|attr| {
                if let Meta::NameValue(meta) = &attr.meta
                    && meta.path.is_ident("path")
                    && let Expr::Lit(lit) = &meta.value
                    && let Lit::Str(s) = &lit.lit
                {
                    Some(dir.join(s.value()))
                } else {
                    None
                }
            });
            let path = explicit.unwrap_or_else(|| {
                let flat = child.with_extension("rs");
                if flat.is_file() {
                    flat
                } else {
                    child.join("mod.rs")
                }
            });
            scan(&path, &child, tokens, violations);
        }
    }
}

#[test]
fn the_next_shell_uses_design_tokens() {
    let root = Path::new("src/ui/next");
    let mut bad = Vec::new();
    scan(
        &root.join("mod.rs"),
        root,
        &root.join("tokens.rs"),
        &mut bad,
    );
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn flags_visual_literals_and_accepts_domain_values_and_computed_layout() {
    let source = r#"
        const CARD_GAP: f32 = 8.0;
        fn draw(ui: &mut Ui) {
            let ink = Color32::from_rgb(10, 20, 30);
            ui.add_space(tokens::GAP * 2.0);
            ui.spacing_mut().item_spacing.y = 5.0;
            ui.set_min_size(egui::vec2(
                tokens::WIDTH,
                12.0,
            ));
            ui.painter().rect_filled(rect, 3.0, Color32::RED);
            ui.painter().add(egui::Shape::circle_filled(center, 6.0, tokens::RAISED));
            ui.painter().add(egui::Shape::rect_filled(rect, 3.0, tokens::PANEL));
            ui.painter().add(egui::Shape::rect_filled(rect, tokens::RADIUS_SMALL, tokens::PANEL));
            let bpm = 120.0;
            let zoom = 0.125..=16.0;
        }
        #[cfg(test)] mod example { fn fixture() { ui.set_width(5.0); } }
    "#;
    let mut guard = Guard::default();
    guard.visit_file(&syn::parse_file(source).unwrap());
    assert_eq!(
        guard.violations,
        [
            "literal dimension in CARD_GAP",
            "direct color Color32::from_rgb",
            "literal dimension in style field assignment",
            "literal dimension in vec2",
            "literal dimension in rect_filled",
            "direct color Color32::RED",
            "literal dimension in Shape::circle_filled",
            "literal dimension in Shape::rect_filled",
        ]
    );
}
