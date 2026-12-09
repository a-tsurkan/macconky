//! Parsed `conky.text`: text runs, `${variables}` and if/else/endif blocks.

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

pub enum TNode {
    Text(String),
    Var(Rc<VarNode>),
    Cond(Rc<IfNode>),
}

/// One `${name args}` occurrence; many variables keep state between updates.
pub struct VarNode {
    #[allow(dead_code)]
    pub id: usize,
    pub name: String,
    pub args: String,
    pub state: RefCell<Option<Box<dyn Any>>>,
    pub arg_nodes: RefCell<Option<Rc<Vec<TNode>>>>,
}

pub struct IfNode {
    pub cond: Rc<VarNode>,
    pub then_b: Vec<TNode>,
    pub else_b: Vec<TNode>,
}

static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

impl VarNode {
    pub fn new(name: &str, args: &str) -> Rc<VarNode> {
        Rc::new(VarNode {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            name: name.to_string(),
            args: args.to_string(),
            state: RefCell::new(None),
            arg_nodes: RefCell::new(None),
        })
    }

    /// Typed per-variable state, created on first use.
    pub fn state<T: Any, R>(&self, init: impl FnOnce() -> T, f: impl FnOnce(&mut T) -> R) -> R {
        let mut slot = self.state.borrow_mut();
        let fresh = !matches!(slot.as_ref(), Some(b) if b.is::<T>());
        if fresh {
            *slot = Some(Box::new(init()));
        }
        f(slot.as_mut().unwrap().downcast_mut::<T>().unwrap())
    }
}

struct Frame {
    cond: Rc<VarNode>,
    then_b: Vec<TNode>,
    else_b: Vec<TNode>,
    in_else: bool,
}

pub fn parse(text: &str, templates: &dyn Fn(usize) -> Option<String>) -> Vec<TNode> {
    let expanded = expand_templates(text, templates, 0);
    let flat = tokenize(&expanded);
    let mut root: Vec<TNode> = Vec::new();
    let mut stack: Vec<Frame> = Vec::new();

    fn push(root: &mut Vec<TNode>, stack: &mut [Frame], n: TNode) {
        if let Some(top) = stack.last_mut() {
            if top.in_else { top.else_b.push(n) } else { top.then_b.push(n) }
        } else {
            root.push(n);
        }
    }

    for tok in flat {
        match tok {
            TNode::Var(v) if v.name.starts_with("if_") => stack.push(Frame { cond: v, then_b: vec![], else_b: vec![], in_else: false }),
            TNode::Var(v) if v.name == "else" => {
                if let Some(top) = stack.last_mut() {
                    top.in_else = true;
                }
            }
            TNode::Var(v) if v.name == "endif" => {
                if let Some(f) = stack.pop() {
                    let node = TNode::Cond(Rc::new(IfNode { cond: f.cond, then_b: f.then_b, else_b: f.else_b }));
                    push(&mut root, &mut stack, node);
                }
            }
            other => push(&mut root, &mut stack, other),
        }
    }
    // Unterminated ifs: close them.
    while let Some(f) = stack.pop() {
        let node = TNode::Cond(Rc::new(IfNode { cond: f.cond, then_b: f.then_b, else_b: f.else_b }));
        push(&mut root, &mut stack, node);
    }
    root
}

pub fn tokenize(text: &str) -> Vec<TNode> {
    let s: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut i = 0;
    let flush = |buf: &mut String, out: &mut Vec<TNode>| {
        if !buf.is_empty() {
            out.push(TNode::Text(std::mem::take(buf)));
        }
    };
    while i < s.len() {
        let c = s[i];
        if c == '$' && i + 1 < s.len() {
            let n = s[i + 1];
            if n == '$' {
                buf.push('$');
                i += 2;
                continue;
            }
            if n == '{' {
                let mut depth = 1;
                let mut j = i + 2;
                while j < s.len() {
                    if s[j] == '{' {
                        depth += 1;
                    }
                    if s[j] == '}' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    j += 1;
                }
                let inner: String = s[i + 2..j.min(s.len())].iter().collect();
                flush(&mut buf, &mut out);
                out.push(TNode::Var(make_var(&inner)));
                i = j + 1;
                continue;
            }
            if n.is_alphabetic() || n == '_' {
                let mut j = i + 1;
                let mut name = String::new();
                while j < s.len() && (s[j].is_alphanumeric() || s[j] == '_') {
                    name.push(s[j]);
                    j += 1;
                }
                flush(&mut buf, &mut out);
                out.push(TNode::Var(VarNode::new(&name, "")));
                i = j;
                continue;
            }
        }
        if c == '\\' && i + 1 < s.len() && s[i + 1] == '#' {
            buf.push('#');
            i += 2;
            continue;
        }
        buf.push(c);
        i += 1;
    }
    flush(&mut buf, &mut out);
    out
}

fn make_var(inner: &str) -> Rc<VarNode> {
    let t = inner.trim();
    match t.find([' ', '\t', '\n']) {
        Some(p) => VarNode::new(&t[..p], t[p..].trim()),
        None => VarNode::new(t, ""),
    }
}

/// Expands `${template0 a b}` with `template0 = [[ … \1 … \2 ]]` from the config.
pub fn expand_templates(text: &str, templates: &dyn Fn(usize) -> Option<String>, depth: usize) -> String {
    if depth >= 10 || !text.contains("${template") {
        return text.to_string();
    }
    let s: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let mut changed = false;
    while i < s.len() {
        let rest_starts = |k: usize, pat: &str| pat.chars().enumerate().all(|(o, c)| s.get(k + o) == Some(&c));
        if rest_starts(i, "${template") && s.get(i + 10).is_some_and(|c| c.is_ascii_digit()) {
            let idx = s[i + 10].to_digit(10).unwrap() as usize;
            let after = i + 11;
            if s.get(after) == Some(&'}') || s.get(after).is_some_and(|c| c.is_whitespace()) {
                // find the matching brace
                let mut depth_b = 1;
                let mut j = i + 2;
                while j < s.len() {
                    if s[j] == '{' {
                        depth_b += 1;
                    }
                    if s[j] == '}' {
                        depth_b -= 1;
                        if depth_b == 0 {
                            break;
                        }
                    }
                    j += 1;
                }
                if let Some(tpl) = templates(idx) {
                    let arg_str: String = s[after..j.min(s.len())].iter().collect();
                    let args = split_template_args(arg_str.trim());
                    let mut body = tpl;
                    for (k, a) in args.iter().enumerate().rev() {
                        if k < 9 {
                            body = body.replace(&format!("\\{}", k + 1), a);
                        }
                    }
                    out.push_str(&body);
                    i = j + 1;
                    changed = true;
                    continue;
                }
            }
        }
        out.push(s[i]);
        i += 1;
    }
    if !changed {
        return text.to_string();
    }
    expand_templates(&out, templates, depth + 1)
}

/// Template arguments are space-separated; `\ ` escapes a space; `${…}` stays one argument.
fn split_template_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut esc = false;
    let mut depth = 0;
    for c in s.chars() {
        if esc {
            cur.push(c);
            esc = false;
            continue;
        }
        if c == '\\' {
            esc = true;
            continue;
        }
        if c == '{' {
            depth += 1;
        }
        if c == '}' {
            depth -= 1;
        }
        if c == ' ' && depth <= 0 {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}
