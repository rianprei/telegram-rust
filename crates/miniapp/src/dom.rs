//! DOM mínimo e parser HTML tolerante para Mini Apps.
//!
//! O documento é uma arena (`Vec<Node>`): cada nó é identificado pelo seu
//! índice ([`NodeId`]), guarda o pai e os filhos por id, e nunca usa
//! ponteiros/`Rc`. Isso mantém o parser simples, sem ciclos de posse, e
//! permite que CSS e layout trabalhem com vetores paralelos indexados pelo
//! mesmo id.
//!
//! O parser aceita o HTML "do mundo real" encontrado em Mini Apps:
//! atributos com/sem aspas e booleanos, elementos void (`<br>`, `<img>`…),
//! comentários e doctype ignorados, entidades básicas (`&amp;`, `&#65;`…),
//! `<script>`/`<style>` capturados como texto cru, tags de fechamento
//! omitidas para os casos comuns (`<li>`, `<p>`, `<td>`…) e fechamentos
//! desencontrados ignorados. Ele nunca falha: qualquer entrada produz um
//! [`Document`] (possivelmente vazio).

/// Identificador de um nó na arena do [`Document`] (índice em `nodes`).
pub type NodeId = usize;

/// Elementos que nunca têm filhos nem tag de fechamento no HTML.
const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Um elemento HTML: nome da tag (sempre minúsculo) e atributos.
///
/// Os atributos preservam a ordem do documento, têm o nome em minúsculo e
/// duplicatas mantêm apenas a primeira ocorrência (como nos navegadores).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Element {
    /// Nome da tag em minúsculas, ex.: `"div"`.
    pub tag: String,
    /// Pares `(nome, valor)`; atributo booleano tem valor vazio.
    pub attributes: Vec<(String, String)>,
}

impl Element {
    /// Valor do atributo `name` (busca sem diferenciar maiúsculas), se houver.
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Atalho para `attr("id")`.
    pub fn id(&self) -> Option<&str> {
        self.attr("id")
    }

    /// Classes do atributo `class`, separadas por espaço.
    pub fn classes(&self) -> Vec<&str> {
        match self.attr("class") {
            Some(class) => class.split_whitespace().collect(),
            None => Vec::new(),
        }
    }

    /// Verdadeiro se o elemento tem a classe `class`.
    pub fn has_class(&self, class: &str) -> bool {
        // Sem coletar Vec: chamado nodes x regras no compute_styles.
        self.attr("class")
            .is_some_and(|c| c.split_whitespace().any(|x| x == class))
    }
}

/// Conteúdo de um nó da arena.
#[derive(Debug, Clone, PartialEq)]
pub enum NodeKind {
    /// Nó sintético raiz do documento (sempre o id `0`).
    Document,
    /// Elemento HTML.
    Element(Element),
    /// Trecho de texto já com entidades decodificadas (exceto dentro de
    /// `<script>`/`<style>`, onde o texto é cru).
    Text(String),
}

/// Um nó da arena: identidade, parentesco e conteúdo.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// Id deste nó (igual ao índice na arena).
    pub id: NodeId,
    /// Pai, ou `None` apenas para a raiz do documento.
    pub parent: Option<NodeId>,
    /// Filhos em ordem de documento.
    pub children: Vec<NodeId>,
    /// Conteúdo do nó.
    pub kind: NodeKind,
}

impl Node {
    /// Nome da tag se o nó for um elemento.
    pub fn tag(&self) -> Option<&str> {
        match &self.kind {
            NodeKind::Element(el) => Some(el.tag.as_str()),
            _ => None,
        }
    }

    /// O elemento, se o nó for um elemento.
    pub fn element(&self) -> Option<&Element> {
        match &self.kind {
            NodeKind::Element(el) => Some(el),
            _ => None,
        }
    }

    /// O texto, se o nó for um nó de texto.
    pub fn text(&self) -> Option<&str> {
        match &self.kind {
            NodeKind::Text(text) => Some(text.as_str()),
            _ => None,
        }
    }

    /// Verdadeiro se o nó é um elemento.
    pub fn is_element(&self) -> bool {
        matches!(self.kind, NodeKind::Element(_))
    }

    /// Verdadeiro se o nó é texto.
    pub fn is_text(&self) -> bool {
        matches!(self.kind, NodeKind::Text(_))
    }
}

/// Documento HTML parseado: arena de nós com raiz sintética.
#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    nodes: Vec<Node>,
    root: NodeId,
}

impl Document {
    /// Parseia `html` de forma tolerante. Nunca falha.
    pub fn parse(html: &str) -> Document {
        Parser::new(html).run()
    }

    /// Id da raiz sintética do documento (sempre `0`).
    pub fn root(&self) -> NodeId {
        self.root
    }

    /// Todos os nós da arena, em ordem de criação (pai antes dos filhos).
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// Nó pelo id, se existir.
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id)
    }

    /// Quantidade de nós na arena (inclui a raiz sintética).
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Verdadeiro se o documento não tem nenhum elemento.
    pub fn is_empty(&self) -> bool {
        self.document_element().is_none()
    }

    /// Primeiro elemento filho da raiz (normalmente `<html>`).
    pub fn document_element(&self) -> Option<NodeId> {
        let root = self.node(self.root)?;
        root.children
            .iter()
            .copied()
            .find(|id| self.node(*id).is_some_and(Node::is_element))
    }

    /// Elemento `<body>`, se houver.
    pub fn body(&self) -> Option<NodeId> {
        self.query_selector("body")
    }

    /// Primeiro elemento com o atributo `id` dado (equivalente ao
    /// `getElementById` do navegador).
    pub fn get_element_by_id(&self, id: &str) -> Option<NodeId> {
        self.nodes.iter().find_map(|node| match &node.kind {
            NodeKind::Element(el) if el.id() == Some(id) => Some(node.id),
            _ => None,
        })
    }

    /// Primeiro elemento que casa com `selector`, em ordem de documento.
    ///
    /// Seletores suportados: `#id`, `.classe`, `tag`, `tag.classe`,
    /// `tag#id`, `*`, `[atributo]`, `[atributo="valor"]`, `:root` e
    /// descendente simples separado por espaço (`"div .item span"`).
    /// `>` é tratado como descendente. Listas com vírgula retornam o
    /// primeiro casamento de qualquer item da lista.
    pub fn query_selector(&self, selector: &str) -> Option<NodeId> {
        let selectors = Selector::parse_list(selector);
        self.nodes
            .iter()
            .filter(|node| node.is_element())
            .find(|node| selectors.iter().any(|s| s.matches(self, node.id)))
            .map(|node| node.id)
    }

    /// Todos os elementos que casam com `selector`, em ordem de documento.
    pub fn query_selector_all(&self, selector: &str) -> Vec<NodeId> {
        let selectors = Selector::parse_list(selector);
        self.nodes
            .iter()
            .filter(|node| node.is_element())
            .filter(|node| selectors.iter().any(|s| s.matches(self, node.id)))
            .map(|node| node.id)
            .collect()
    }

    /// Texto concatenado do nó e de todos os descendentes
    /// (equivalente ao `textContent`).
    pub fn text_content(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.collect_text(id, &mut out);
        out
    }

    fn collect_text(&self, id: NodeId, out: &mut String) {
        if let Some(node) = self.node(id) {
            if let NodeKind::Text(text) = &node.kind {
                out.push_str(text);
            }
            for child in &node.children {
                self.collect_text(*child, out);
            }
        }
    }

    /// Conteúdo cru de cada `<style>` do documento, em ordem.
    pub fn style_texts(&self) -> Vec<String> {
        self.raw_texts_of("style")
    }

    /// Conteúdo cru de cada `<script>` do documento, em ordem.
    pub fn script_texts(&self) -> Vec<String> {
        self.raw_texts_of("script")
    }

    fn raw_texts_of(&self, tag: &str) -> Vec<String> {
        self.query_selector_all(tag)
            .into_iter()
            .map(|id| self.text_content(id))
            .collect()
    }

    /// Texto do `<title>`, se houver (sem espaços nas pontas).
    pub fn title(&self) -> Option<String> {
        let id = self.query_selector("title")?;
        let title = self.text_content(id).trim().to_string();
        if title.is_empty() {
            None
        } else {
            Some(title)
        }
    }

    /// Define/replace um atributo do elemento (mutação vinda do JS).
    pub fn set_attr(&mut self, id: NodeId, name: &str, value: &str) {
        if let Some(node) = self.nodes.get_mut(id) {
            if let NodeKind::Element(el) = &mut node.kind {
                if let Some(pair) = el
                    .attributes
                    .iter_mut()
                    .find(|(n, _)| n.eq_ignore_ascii_case(name))
                {
                    pair.1 = value.to_string();
                } else {
                    el.attributes
                        .push((name.to_ascii_lowercase(), value.to_string()));
                }
            }
        }
    }

    /// Remove um atributo do elemento.
    pub fn remove_attr(&mut self, id: NodeId, name: &str) {
        if let Some(node) = self.nodes.get_mut(id) {
            if let NodeKind::Element(el) = &mut node.kind {
                el.attributes.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
            }
        }
    }

    /// Substitui os filhos do nó por um único nó de texto
    /// (`textContent = ...` do JS). Filhos antigos ficam órfãos na
    /// arena (sem pai), fora do layout.
    pub fn set_text_content(&mut self, id: NodeId, text: &str) {
        let old_children = match self.nodes.get_mut(id) {
            Some(node) => std::mem::take(&mut node.children),
            None => return,
        };
        for child in old_children {
            if let Some(node) = self.nodes.get_mut(child) {
                node.parent = None;
            }
        }
        if text.is_empty() {
            return;
        }
        let text_id = self.nodes.len();
        self.nodes.push(Node {
            id: text_id,
            parent: Some(id),
            children: Vec::new(),
            kind: NodeKind::Text(text.to_string()),
        });
        if let Some(node) = self.nodes.get_mut(id) {
            node.children.push(text_id);
        }
    }

    /// Substitui os filhos do nó pelo fragmento HTML parseado
    /// (`innerHTML = ...` do JS, subset).
    pub fn set_inner_html(&mut self, id: NodeId, html: &str) {
        let fragment = Document::parse(html);
        let old_children = match self.nodes.get_mut(id) {
            Some(node) => std::mem::take(&mut node.children),
            None => return,
        };
        for child in old_children {
            if let Some(node) = self.nodes.get_mut(child) {
                node.parent = None;
            }
        }
        // Copia os nós do fragmento (menos raiz/html/head/body
        // sintéticos) remapeando ids para o fim da arena.
        let body_children: Vec<NodeId> = match fragment.body() {
            Some(body) => fragment
                .node(body)
                .map(|n| n.children.clone())
                .unwrap_or_default(),
            None => fragment
                .node(fragment.root())
                .map(|n| n.children.clone())
                .unwrap_or_default(),
        };
        let mut remap: std::collections::HashMap<NodeId, NodeId> = Default::default();
        for old in body_children {
            self.copy_subtree(&fragment, old, id, &mut remap);
        }
    }

    fn copy_subtree(
        &mut self,
        from: &Document,
        old: NodeId,
        parent: NodeId,
        remap: &mut std::collections::HashMap<NodeId, NodeId>,
    ) {
        let Some(src) = from.node(old) else { return };
        let new_id = self.nodes.len();
        remap.insert(old, new_id);
        let children = src.children.clone();
        self.nodes.push(Node {
            id: new_id,
            parent: Some(parent),
            children: Vec::new(),
            kind: src.kind.clone(),
        });
        if let Some(node) = self.nodes.get_mut(parent) {
            node.children.push(new_id);
        }
        for child in children {
            self.copy_subtree(from, child, new_id, remap);
        }
    }

    /// Cria um elemento novo como filho de `parent`
    /// (`document.createElement` + `appendChild` do JS).
    pub fn append_element(&mut self, parent: NodeId, tag: &str) -> Option<NodeId> {
        self.nodes.get(parent)?;
        let id = self.nodes.len();
        self.nodes.push(Node {
            id,
            parent: Some(parent),
            children: Vec::new(),
            kind: NodeKind::Element(Element {
                tag: tag.to_ascii_lowercase(),
                attributes: Vec::new(),
            }),
        });
        if let Some(node) = self.nodes.get_mut(parent) {
            node.children.push(id);
        }
        Some(id)
    }

    /// Ancestrais do nó, do pai imediato até a raiz.
    pub fn ancestors(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut current = self.node(id).and_then(|node| node.parent);
        while let Some(parent) = current {
            out.push(parent);
            current = self.node(parent).and_then(|node| node.parent);
        }
        out
    }
}

/// Um seletor simples: combinação opcional de tag, id, classes e atributos.
///
/// `*` (universal) é representado por todos os campos vazios.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SimpleSelector {
    /// Tag exigida (minúscula), ou `None` para qualquer tag.
    pub tag: Option<String>,
    /// Id exigido, ou `None`.
    pub id: Option<String>,
    /// Classes exigidas (todas precisam estar presentes).
    pub classes: Vec<String>,
    /// Atributos exigidos: `(nome, valor)`; valor `None` exige só presença.
    pub attributes: Vec<(String, Option<String>)>,
    /// `:root` — casa com o elemento raiz (`<html>` ou o primeiro elemento).
    pub root: bool,
    /// Pseudo-classes não suportadas (`:hover` etc.) marcam o seletor para
    /// nunca casar, em vez de aplicar o estilo sempre.
    pub never_matches: bool,
}

impl SimpleSelector {
    /// Especificidade CSS `(ids, classes/atributos/pseudo, tags)`.
    pub fn specificity(&self) -> (u32, u32, u32) {
        let ids = u32::from(self.id.is_some());
        let classes =
            self.classes.len() as u32 + self.attributes.len() as u32 + u32::from(self.root);
        let tags = u32::from(self.tag.is_some());
        (ids, classes, tags)
    }

    /// Verdadeiro se o nó casa com este seletor simples.
    pub fn matches(&self, doc: &Document, node_id: NodeId) -> bool {
        if self.never_matches {
            return false;
        }
        let Some(node) = doc.node(node_id) else {
            return false;
        };
        let Some(element) = node.element() else {
            return false;
        };
        if self.root && doc.document_element() != Some(node_id) {
            return false;
        }
        if let Some(tag) = &self.tag {
            if element.tag != *tag {
                return false;
            }
        }
        if let Some(id) = &self.id {
            if element.id() != Some(id.as_str()) {
                return false;
            }
        }
        if !self.classes.iter().all(|c| element.has_class(c)) {
            return false;
        }
        self.attributes.iter().all(|(name, value)| match value {
            Some(expected) => element.attr(name) == Some(expected.as_str()),
            None => element.attr(name).is_some(),
        })
    }
}

/// Seletor completo: cadeia de seletores simples ligados por descendência.
///
/// O último item é o alvo; os anteriores precisam casar com ancestrais,
/// em ordem (não necessariamente o pai imediato).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Selector {
    /// Partes da cadeia, da mais externa para o alvo.
    pub parts: Vec<SimpleSelector>,
}

impl Selector {
    /// Parseia um seletor único (sem vírgulas). Retorna `None` se vazio.
    pub fn parse(text: &str) -> Option<Selector> {
        let mut parts = Vec::new();
        for chunk in text.split(|c: char| c.is_whitespace() || c == '>') {
            let chunk = chunk.trim();
            if chunk.is_empty() || chunk == "+" || chunk == "~" {
                continue;
            }
            parts.push(parse_simple_selector(chunk));
        }
        if parts.is_empty() {
            None
        } else {
            Some(Selector { parts })
        }
    }

    /// Parseia uma lista separada por vírgulas (`"h1, .titulo"`).
    pub fn parse_list(text: &str) -> Vec<Selector> {
        text.split(',').filter_map(Selector::parse).collect()
    }

    /// Especificidade total: soma das partes.
    pub fn specificity(&self) -> (u32, u32, u32) {
        self.parts.iter().fold((0, 0, 0), |acc, part| {
            let s = part.specificity();
            (acc.0 + s.0, acc.1 + s.1, acc.2 + s.2)
        })
    }

    /// Verdadeiro se o nó casa com o seletor (incluindo ancestrais).
    pub fn matches(&self, doc: &Document, node_id: NodeId) -> bool {
        match self.parts.len() {
            0 => false,
            len => self.matches_part(doc, len - 1, node_id),
        }
    }

    fn matches_part(&self, doc: &Document, part: usize, node_id: NodeId) -> bool {
        let Some(simple) = self.parts.get(part) else {
            return false;
        };
        if !simple.matches(doc, node_id) {
            return false;
        }
        if part == 0 {
            return true;
        }
        // Sobe pelos pais sem coletar Vec de ancestrais por nível.
        let mut current = doc.node(node_id).and_then(|node| node.parent);
        while let Some(ancestor) = current {
            if self.matches_part(doc, part - 1, ancestor) {
                return true;
            }
            current = doc.node(ancestor).and_then(|node| node.parent);
        }
        false
    }
}

/// Parseia um seletor simples como `div.item#principal[type="text"]`.
fn parse_simple_selector(text: &str) -> SimpleSelector {
    let chars: Vec<char> = text.chars().collect();
    let mut selector = SimpleSelector::default();
    let mut i = 0;
    let read_ident = |chars: &[char], start: usize| -> (String, usize) {
        let mut end = start;
        while end < chars.len() {
            let c = chars[end];
            if c.is_alphanumeric() || c == '-' || c == '_' {
                end += 1;
            } else {
                break;
            }
        }
        (chars[start..end].iter().collect(), end)
    };
    while i < chars.len() {
        match chars[i] {
            '*' => i += 1,
            '#' => {
                let (ident, next) = read_ident(&chars, i + 1);
                if !ident.is_empty() {
                    selector.id = Some(ident);
                }
                i = next.max(i + 1);
            }
            '.' => {
                let (ident, next) = read_ident(&chars, i + 1);
                if !ident.is_empty() {
                    selector.classes.push(ident);
                }
                i = next.max(i + 1);
            }
            ':' => {
                // Pseudo-classe/elemento: só `:root` é suportado.
                let start = if chars.get(i + 1) == Some(&':') {
                    i + 2
                } else {
                    i + 1
                };
                let (name, next) = read_ident(&chars, start);
                if name.eq_ignore_ascii_case("root") {
                    selector.root = true;
                } else {
                    selector.never_matches = true;
                }
                i = next.max(i + 1);
                // Descarta argumentos de pseudo funcional, ex.: :not(.x).
                if chars.get(i) == Some(&'(') {
                    let mut depth = 0usize;
                    while i < chars.len() {
                        match chars[i] {
                            '(' => depth += 1,
                            ')' => {
                                depth = depth.saturating_sub(1);
                                if depth == 0 {
                                    i += 1;
                                    break;
                                }
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                }
            }
            '[' => {
                let mut end = i + 1;
                while end < chars.len() && chars[end] != ']' {
                    end += 1;
                }
                let inner: String = chars[i + 1..end.min(chars.len())].iter().collect();
                if let Some((name, value)) = inner.split_once('=') {
                    let value = value
                        .trim()
                        .trim_matches(|c| c == '"' || c == '\'')
                        .to_string();
                    selector
                        .attributes
                        .push((name.trim().to_ascii_lowercase(), Some(value)));
                } else if !inner.trim().is_empty() {
                    selector
                        .attributes
                        .push((inner.trim().to_ascii_lowercase(), None));
                }
                i = end + 1;
            }
            c if c.is_alphanumeric() || c == '-' || c == '_' => {
                let (ident, next) = read_ident(&chars, i);
                if selector.tag.is_none() && !ident.is_empty() {
                    selector.tag = Some(ident.to_ascii_lowercase());
                }
                i = next.max(i + 1);
            }
            _ => i += 1,
        }
    }
    selector
}

/// Decodifica entidades HTML básicas: nomeadas comuns, `&#123;` e `&#x1F600;`.
///
/// Entidades desconhecidas são mantidas como estão.
pub fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        match after.find(';') {
            Some(end) if end <= 10 => {
                let entity = &after[..end];
                match decode_entity(entity) {
                    Some(decoded) => {
                        out.push_str(&decoded);
                        rest = &after[end + 1..];
                    }
                    None => {
                        out.push('&');
                        rest = after;
                    }
                }
            }
            _ => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<String> {
    if let Some(number) = entity.strip_prefix('#') {
        let code = if let Some(hex) = number
            .strip_prefix('x')
            .or_else(|| number.strip_prefix('X'))
        {
            u32::from_str_radix(hex, 16).ok()?
        } else {
            number.parse::<u32>().ok()?
        };
        return char::from_u32(code).map(|c| c.to_string());
    }
    let decoded = match entity {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => "\u{00a0}",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "hellip" => "…",
        "mdash" => "—",
        "ndash" => "–",
        "laquo" => "«",
        "raquo" => "»",
        "times" => "×",
        "divide" => "÷",
        "plusmn" => "±",
        "deg" => "°",
        "middot" => "·",
        "bull" => "•",
        "euro" => "€",
        "pound" => "£",
        "yen" => "¥",
        "cent" => "¢",
        "sect" => "§",
        "para" => "¶",
        "micro" => "µ",
        "iexcl" => "¡",
        "iquest" => "¿",
        "szlig" => "ß",
        "agrave" => "à",
        "aacute" => "á",
        "acirc" => "â",
        "atilde" => "ã",
        "ccedil" => "ç",
        "eacute" => "é",
        "ecirc" => "ê",
        "iacute" => "í",
        "oacute" => "ó",
        "ocirc" => "ô",
        "otilde" => "õ",
        "uacute" => "ú",
        "Agrave" => "À",
        "Aacute" => "Á",
        "Acirc" => "Â",
        "Atilde" => "Ã",
        "Ccedil" => "Ç",
        "Eacute" => "É",
        "Ecirc" => "Ê",
        "Iacute" => "Í",
        "Oacute" => "Ó",
        "Ocirc" => "Ô",
        "Otilde" => "Õ",
        "Uacute" => "Ú",
        _ => return None,
    };
    Some(decoded.to_string())
}

/// Parser interno sobre `Vec<char>` (simples e seguro para UTF-8).
struct Parser {
    chars: Vec<char>,
    pos: usize,
    nodes: Vec<Node>,
    /// Pilha de elementos abertos; o fundo é a raiz do documento.
    stack: Vec<NodeId>,
}

impl Parser {
    fn new(html: &str) -> Parser {
        let root = Node {
            id: 0,
            parent: None,
            children: Vec::new(),
            kind: NodeKind::Document,
        };
        Parser {
            chars: html.chars().collect(),
            pos: 0,
            nodes: vec![root],
            stack: vec![0],
        }
    }

    fn run(mut self) -> Document {
        while self.pos < self.chars.len() {
            if self.starts_with("<!--") {
                self.skip_comment();
            } else if self.starts_with("<!") || self.starts_with("<?") {
                self.skip_until_gt();
            } else if self.starts_with("</") {
                self.parse_close_tag();
            } else if self.current() == Some('<') && self.peek(1).is_some_and(|c| c.is_alphabetic())
            {
                self.parse_open_tag();
            } else {
                self.parse_text();
            }
        }
        Document {
            nodes: self.nodes,
            root: 0,
        }
    }

    fn current(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn starts_with(&self, pattern: &str) -> bool {
        pattern
            .chars()
            .enumerate()
            .all(|(i, c)| self.peek(i) == Some(c))
    }

    fn starts_with_ci(&self, pattern: &str) -> bool {
        pattern.chars().enumerate().all(|(i, c)| {
            self.peek(i)
                .is_some_and(|actual| actual.eq_ignore_ascii_case(&c))
        })
    }

    fn skip_comment(&mut self) {
        // Consome "<!--" e procura "-->".
        self.pos += 4;
        while self.pos < self.chars.len() && !self.starts_with("-->") {
            self.pos += 1;
        }
        self.pos = (self.pos + 3).min(self.chars.len());
    }

    fn skip_until_gt(&mut self) {
        while self.pos < self.chars.len() && self.current() != Some('>') {
            self.pos += 1;
        }
        self.pos = (self.pos + 1).min(self.chars.len());
    }

    fn skip_whitespace(&mut self) {
        while self.current().is_some_and(|c| c.is_whitespace()) {
            self.pos += 1;
        }
    }

    fn read_name(&mut self) -> String {
        let start = self.pos;
        while self
            .current()
            .is_some_and(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == ':')
        {
            self.pos += 1;
        }
        self.chars[start..self.pos]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase()
    }

    fn add_node(&mut self, kind: NodeKind) -> NodeId {
        let id = self.nodes.len();
        let parent = self.stack.last().copied();
        self.nodes.push(Node {
            id,
            parent,
            children: Vec::new(),
            kind,
        });
        if let Some(parent_id) = parent {
            if let Some(parent_node) = self.nodes.get_mut(parent_id) {
                parent_node.children.push(id);
            }
        }
        id
    }

    fn parse_text(&mut self) {
        let start = self.pos;
        // Um '<' que não abre marcação é texto literal.
        if self.current() == Some('<') {
            self.pos += 1;
        }
        while self.pos < self.chars.len() && self.current() != Some('<') {
            self.pos += 1;
        }
        let raw: String = self.chars[start..self.pos].iter().collect();
        if !raw.is_empty() {
            let text = decode_entities(&raw);
            self.add_node(NodeKind::Text(text));
        }
    }

    fn parse_close_tag(&mut self) {
        self.pos += 2; // "</"
        let name = self.read_name();
        self.skip_until_gt();
        if name.is_empty() {
            return;
        }
        // Fecha o elemento correspondente e tudo que estiver aberto dentro
        // dele; fechamento sem abertura é ignorado.
        if let Some(index) = self
            .stack
            .iter()
            .rposition(|id| self.tag_of(*id) == Some(name.as_str()))
        {
            if index > 0 {
                self.stack.truncate(index);
            }
        }
    }

    fn tag_of(&self, id: NodeId) -> Option<&str> {
        self.nodes.get(id).and_then(Node::tag)
    }

    /// Fecha implicitamente elementos cujo fechamento é opcional no HTML
    /// quando um irmão do mesmo tipo começa (ex.: `<li>a<li>b`).
    fn implied_close(&mut self, new_tag: &str) {
        let closes: &[&str] = match new_tag {
            "li" => &["li"],
            "dt" | "dd" => &["dt", "dd"],
            "option" => &["option"],
            "td" | "th" => &["td", "th"],
            "tr" => &["td", "th", "tr"],
            "body" => &["head"],
            "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "nav" | "ul"
            | "ol" | "table" | "form" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote"
            | "pre" | "hr" => &["p"],
            _ => &[],
        };
        while self.stack.len() > 1 {
            let top = self.stack.last().copied().unwrap_or(0);
            match self.tag_of(top) {
                Some(tag) if closes.contains(&tag) => {
                    self.stack.pop();
                }
                _ => break,
            }
        }
    }

    fn parse_open_tag(&mut self) {
        self.pos += 1; // '<'
        let tag = self.read_name();
        let mut attributes: Vec<(String, String)> = Vec::new();
        let mut self_closing = false;
        loop {
            self.skip_whitespace();
            match self.current() {
                None => break,
                Some('>') => {
                    self.pos += 1;
                    break;
                }
                Some('/') => {
                    self.pos += 1;
                    if self.current() == Some('>') {
                        self.pos += 1;
                        self_closing = true;
                        break;
                    }
                }
                Some(_) => {
                    if let Some((name, value)) = self.parse_attribute() {
                        if !attributes.iter().any(|(n, _)| *n == name) {
                            attributes.push((name, value));
                        }
                    }
                }
            }
        }
        if tag.is_empty() {
            return;
        }
        self.implied_close(&tag);
        let id = self.add_node(NodeKind::Element(Element {
            tag: tag.clone(),
            attributes,
        }));
        if self_closing || VOID_ELEMENTS.contains(&tag.as_str()) {
            return;
        }
        if tag == "script" || tag == "style" {
            self.capture_raw_text(&tag, id);
            return;
        }
        self.stack.push(id);
    }

    fn parse_attribute(&mut self) -> Option<(String, String)> {
        let start = self.pos;
        while self
            .current()
            .is_some_and(|c| !c.is_whitespace() && c != '=' && c != '>' && c != '/')
        {
            self.pos += 1;
        }
        if self.pos == start {
            // Caractere inesperado: avança para não travar.
            self.pos += 1;
            return None;
        }
        let name: String = self.chars[start..self.pos]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase();
        self.skip_whitespace();
        if self.current() != Some('=') {
            return Some((name, String::new()));
        }
        self.pos += 1; // '='
        self.skip_whitespace();
        let value = match self.current() {
            Some(quote @ ('"' | '\'')) => {
                self.pos += 1;
                let value_start = self.pos;
                while self.current().is_some_and(|c| c != quote) {
                    self.pos += 1;
                }
                let value: String = self.chars[value_start..self.pos].iter().collect();
                if self.current() == Some(quote) {
                    self.pos += 1;
                }
                value
            }
            _ => {
                let value_start = self.pos;
                while self
                    .current()
                    .is_some_and(|c| !c.is_whitespace() && c != '>')
                {
                    self.pos += 1;
                }
                let mut value: String = self.chars[value_start..self.pos].iter().collect();
                // `<br class=x/>`: a barra final é do fechamento, não do valor.
                if value.ends_with('/') && self.current() == Some('>') {
                    value.pop();
                }
                value
            }
        };
        Some((name, decode_entities(&value)))
    }

    /// Captura o conteúdo de `<script>`/`<style>` como texto cru até a tag
    /// de fechamento correspondente (sem decodificar entidades).
    fn capture_raw_text(&mut self, tag: &str, element_id: NodeId) {
        let closer = format!("</{tag}");
        let start = self.pos;
        let mut end = self.chars.len();
        let mut scan = self.pos;
        while scan < self.chars.len() {
            let saved = self.pos;
            self.pos = scan;
            let found = self.starts_with_ci(&closer);
            self.pos = saved;
            if found {
                end = scan;
                break;
            }
            scan += 1;
        }
        let raw: String = self.chars[start..end].iter().collect();
        self.pos = end;
        if !raw.is_empty() {
            self.stack.push(element_id);
            self.add_node(NodeKind::Text(raw));
            self.stack.pop();
        }
        // Consome a tag de fechamento, se existir.
        if self.starts_with_ci(&closer) {
            self.skip_until_gt();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_basico_com_atributos_e_texto() {
        let doc = Document::parse(
            r#"<!DOCTYPE html><html><head><title>Loja</title></head>
               <body><div id="app" class="tela principal" data-x=1 hidden>
               <p>Olá &amp; bem-vindo &#33;</p><br><img src="a.png" width="40">
               </div></body></html>"#,
        );
        assert_eq!(doc.title().as_deref(), Some("Loja"));
        let app = doc.get_element_by_id("app").expect("div#app");
        let node = doc.node(app).expect("nó");
        let element = node.element().expect("elemento");
        assert_eq!(element.tag, "div");
        assert!(element.has_class("principal"));
        assert_eq!(element.attr("data-x"), Some("1"));
        assert_eq!(element.attr("hidden"), Some(""));
        assert!(doc.text_content(app).contains("Olá & bem-vindo !"));
        // Void elements não engolem os irmãos seguintes.
        let img = doc.query_selector("img").expect("img");
        assert_eq!(doc.node(img).and_then(|n| n.parent), Some(app));
    }

    #[test]
    fn comentarios_e_script_style_crus() {
        let doc = Document::parse(
            "<!-- comentário <div> --><style>.a > .b { color: red; }</style>\
             <script>if (a < b) { go(\"</div>\"); }</script><p>fim</p>",
        );
        assert_eq!(doc.style_texts(), vec![".a > .b { color: red; }"]);
        assert_eq!(doc.script_texts().len(), 1);
        assert!(doc.script_texts()[0].contains("a < b"));
        assert!(doc.query_selector("p").is_some());
        assert!(doc.query_selector("div").is_none());
    }

    #[test]
    fn fechamentos_omitidos_e_desencontrados() {
        let doc = Document::parse("<ul><li>um<li>dois<li>três</ul><p>a<p>b</span>");
        let items = doc.query_selector_all("li");
        assert_eq!(items.len(), 3);
        assert_eq!(doc.text_content(items[1]).trim(), "dois");
        assert_eq!(doc.query_selector_all("p").len(), 2);
    }

    #[test]
    fn seletores_id_classe_tag_descendente() {
        let doc = Document::parse(
            r#"<div id="app"><section class="lista">
                 <article class="item destaque">A</article>
                 <article class="item">B</article>
                 <span class="item">C</span>
               </section></div>"#,
        );
        assert_eq!(doc.query_selector_all(".item").len(), 3);
        assert_eq!(doc.query_selector_all("article.item").len(), 2);
        assert_eq!(doc.query_selector_all("#app .destaque").len(), 1);
        assert_eq!(doc.query_selector_all("section article").len(), 2);
        assert_eq!(doc.query_selector_all("*").len(), 5);
        let destaque = doc.query_selector(".destaque").expect("destaque");
        assert_eq!(doc.text_content(destaque), "A");
        assert!(doc.query_selector(".inexistente").is_none());
    }

    #[test]
    fn entidades_basicas() {
        assert_eq!(
            decode_entities("&lt;a&gt; &quot;x&quot; &#65; &#x42; &copy; &desconhecida;"),
            "<a> \"x\" A B © &desconhecida;"
        );
    }

    #[test]
    fn entrada_quebrada_nao_panica() {
        for html in [
            "",
            "<",
            "<div",
            "</p>",
            "<div class=",
            "a < b",
            "<!-- sem fim",
        ] {
            let doc = Document::parse(html);
            let _ = doc.query_selector_all("*");
        }
    }
}
