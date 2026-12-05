import Foundation

/// A parsed `conky.text` tree.
enum TNode {
    case text(String)
    case variable(VarNode)
    case conditional(IfNode)
}

/// One `${name args}` occurrence. It's a class because many variables keep state
/// between updates (graph history, exec output, scroll position…).
final class VarNode {
    let name: String
    let args: String
    var state: AnyObject?
    var argNodes: [TNode]?

    init(name: String, args: String) {
        self.name = name
        self.args = args
    }
}

final class IfNode {
    let condition: VarNode
    var thenBranch: [TNode] = []
    var elseBranch: [TNode] = []
    var inElse = false

    init(condition: VarNode) { self.condition = condition }
}

enum TemplateParser {
    /// Parses template text into a tree, handling if/else/endif nesting.
    static func parse(_ text: String, templates: (Int) -> String? = { _ in nil }) -> [TNode] {
        let expanded = expandTemplates(text, templates: templates, depth: 0)
        let flat = tokenize(expanded)
        var root: [TNode] = []
        var stack: [IfNode] = []

        func append(_ n: TNode) {
            if let top = stack.last {
                if top.inElse { top.elseBranch.append(n) } else { top.thenBranch.append(n) }
            } else {
                root.append(n)
            }
        }

        for tok in flat {
            switch tok {
            case .text:
                append(tok)
            case .variable(let v):
                if v.name.hasPrefix("if_") {
                    let node = IfNode(condition: v)
                    append(.conditional(node))
                    stack.append(node)
                } else if v.name == "else" {
                    if let top = stack.last { top.inElse = true }
                } else if v.name == "endif" {
                    if !stack.isEmpty { stack.removeLast() }
                } else {
                    append(tok)
                }
            case .conditional:
                append(tok)
            }
        }
        return root
    }

    /// Flat tokenization: text runs and variables.
    static func tokenize(_ text: String) -> [TNode] {
        var out: [TNode] = []
        var buf = ""
        let s = Array(text)
        var i = 0

        func flush() {
            if !buf.isEmpty { out.append(.text(buf)); buf = "" }
        }

        while i < s.count {
            let c = s[i]
            if c == "$" && i + 1 < s.count {
                let n = s[i + 1]
                if n == "$" {
                    buf.append("$"); i += 2; continue
                }
                if n == "{" {
                    var depth = 1
                    var j = i + 2
                    while j < s.count {
                        if s[j] == "{" { depth += 1 }
                        if s[j] == "}" { depth -= 1; if depth == 0 { break } }
                        j += 1
                    }
                    let inner = String(s[(i + 2)..<min(j, s.count)])
                    flush()
                    out.append(.variable(makeVar(inner)))
                    i = j + 1
                    continue
                }
                if n.isLetter || n == "_" {
                    var j = i + 1
                    var name = ""
                    while j < s.count, s[j].isLetter || s[j].isNumber || s[j] == "_" {
                        name.append(s[j]); j += 1
                    }
                    flush()
                    out.append(.variable(VarNode(name: name, args: "")))
                    i = j
                    continue
                }
            }
            if c == "\\" && i + 1 < s.count && s[i + 1] == "#" {
                buf.append("#"); i += 2; continue
            }
            buf.append(c)
            i += 1
        }
        flush()
        return out
    }

    private static func makeVar(_ inner: String) -> VarNode {
        let trimmed = inner.trimmingCharacters(in: .whitespacesAndNewlines)
        if let sp = trimmed.firstIndex(where: { $0 == " " || $0 == "\t" || $0 == "\n" }) {
            let name = String(trimmed[..<sp])
            let args = String(trimmed[sp...]).trimmingCharacters(in: .whitespacesAndNewlines)
            return VarNode(name: name, args: args)
        }
        return VarNode(name: trimmed, args: "")
    }

    /// Expands `${template0 a b}` using `template0 = [[ ... \1 ... \2 ]]` from the config.
    static func expandTemplates(_ text: String, templates: (Int) -> String?, depth: Int) -> String {
        guard depth < 10, text.contains("template") else { return text }
        let pattern = #"\$\{template([0-9])(?:\s+((?:[^{}]|\{[^{}]*\})*))?\}"#
        guard let re = try? NSRegularExpression(pattern: pattern) else { return text }
        let ns = text as NSString
        var result = ""
        var last = 0
        var changed = false
        for m in re.matches(in: text, range: NSRange(location: 0, length: ns.length)) {
            let idx = Int(ns.substring(with: m.range(at: 1))) ?? 0
            guard let tpl = templates(idx) else { continue }
            result += ns.substring(with: NSRange(location: last, length: m.range.location - last))
            let argStr = m.range(at: 2).location != NSNotFound ? ns.substring(with: m.range(at: 2)) : ""
            let args = splitTemplateArgs(argStr)
            var body = tpl
            for (k, a) in args.enumerated().reversed() where k < 9 {
                body = body.replacingOccurrences(of: "\\\(k + 1)", with: a)
            }
            result += body
            last = m.range.location + m.range.length
            changed = true
        }
        guard changed else { return text }
        result += ns.substring(from: last)
        return expandTemplates(result, templates: templates, depth: depth + 1)
    }

    /// Template arguments are space-separated; `\ ` escapes a space.
    private static func splitTemplateArgs(_ s: String) -> [String] {
        var out: [String] = []
        var cur = ""
        var esc = false
        for c in s {
            if esc { cur.append(c); esc = false; continue }
            if c == "\\" { esc = true; continue }
            if c == " " {
                if !cur.isEmpty { out.append(cur); cur = "" }
                continue
            }
            cur.append(c)
        }
        if !cur.isEmpty { out.append(cur) }
        return out
    }
}
