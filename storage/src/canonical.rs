//! Restricted canonical JSON: objects, arrays, strings, and booleans only.
//!
//! Numbers, null, duplicate decoded keys, invalid UTF-8, and malformed JSON
//! are rejected at parse time. Canonical encoding sorts object keys by
//! Unicode code point, uses two-space indentation, minimal escapes, and a
//! single trailing LF. Parsing and encoding use explicit stacks, so deeply
//! nested documents never overflow the call stack.

use crate::StorageError;
use std::fmt;
use std::sync::Arc;

pub(crate) type NodeId = usize;

/// A node owns only flat collections of indices. In particular, no node owns
/// another node, so destroying an arena does not recurse with its depth.
#[derive(Debug)]
pub(crate) enum Node {
    Object(Vec<(String, NodeId)>),
    Array(Vec<NodeId>),
    String(String),
    Bool(bool),
}

#[derive(Debug)]
pub(crate) struct Document {
    pub(crate) nodes: Vec<Node>,
    pub(crate) root: NodeId,
}

/// A restricted JSON value: objects, arrays, strings, and booleans only.
///
/// Cloning shares the immutable flat arena. Parsing and canonical encoding use
/// explicit stacks, and destroying the last clone destroys a flat `Vec` of
/// nodes rather than a recursively nested value.
#[derive(Clone, Debug)]
pub struct CanonicalValue {
    pub(crate) document: Arc<Document>,
}

struct Comparison {
    result: Result<(), StorageError>,
    #[cfg(debug_assertions)]
    position: usize,
    #[cfg(debug_assertions)]
    emissions: usize,
}

/// A borrowed, immutable view of a [`CanonicalValue`].
///
/// Views borrow the existing arena directly; inspecting a value never reparses
/// or recursively owns its children. Arena indices remain private.
#[derive(Clone, Copy, Debug)]
pub enum CanonicalValueRef<'a> {
    Object(CanonicalObjectRef<'a>),
    Array(CanonicalArrayRef<'a>),
    String(&'a str),
    Bool(bool),
}

/// A borrowed object view. Iteration follows canonical code-point key order.
#[derive(Clone, Copy)]
pub struct CanonicalObjectRef<'a> {
    pub(crate) document: &'a Document,
    pub(crate) id: NodeId,
    pub(crate) members: &'a [(String, NodeId)],
}

/// A borrowed array view. Indices are bounds-checked by [`CanonicalArrayRef::get`].
#[derive(Clone, Copy)]
pub struct CanonicalArrayRef<'a> {
    pub(crate) document: &'a Document,
    pub(crate) id: NodeId,
    pub(crate) elements: &'a [NodeId],
}

impl fmt::Debug for CanonicalObjectRef<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CanonicalObjectRef")
            .field("len", &self.len())
            .finish()
    }
}

impl fmt::Debug for CanonicalArrayRef<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CanonicalArrayRef")
            .field("len", &self.len())
            .finish()
    }
}

impl CanonicalValue {
    /// Parses restricted JSON without requiring its layout to be canonical.
    /// Numbers, null, duplicate decoded keys, invalid UTF-8, and malformed JSON
    /// are rejected. Use [`CanonicalValue::from_canonical_bytes`] when the input
    /// must also be byte-for-byte canonical.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, StorageError> {
        Ok(Self {
            document: Arc::new(parse(bytes)?),
        })
    }

    /// Parses restricted JSON and requires the exact canonical encoding,
    /// including key order, escapes, indentation, and the final LF.
    pub fn from_canonical_bytes(bytes: &[u8]) -> Result<Self, StorageError> {
        let value = Self::from_json_bytes(bytes)?;
        value.require_canonical(bytes)?;
        Ok(value)
    }

    /// Borrows the root value without reparsing or exposing mutable arena state.
    pub fn view(&self) -> CanonicalValueRef<'_> {
        CanonicalValueRef::new(self.document.as_ref(), self.document.root)
    }

    /// Encodes this value in the canonical form, including its final LF.
    pub fn to_canonical_bytes(&self) -> Vec<u8> {
        let mut output = Vec::new();
        match encode_document(&self.document, &mut VecSink(&mut output)) {
            Ok(()) => output,
            Err(_) => unreachable!("writing canonical JSON to a Vec cannot fail"),
        }
    }

    pub fn string(value: impl Into<String>) -> Self {
        Self::from_document(vec![Node::String(value.into())], 0)
    }

    pub fn boolean(value: bool) -> Self {
        Self::from_document(vec![Node::Bool(value)], 0)
    }

    /// Builds an array by iteratively copying each child's flat arena.
    pub fn array(values: impl IntoIterator<Item = CanonicalValue>) -> Self {
        let mut nodes = Vec::new();
        let mut elements = Vec::new();
        for value in values {
            elements.push(append_arena(&mut nodes, &value));
        }
        let root = push_node(&mut nodes, Node::Array(elements));
        Self::from_document(nodes, root)
    }

    /// Builds an object, sorting decoded keys by Unicode code point and
    /// rejecting duplicates instead of overwriting an earlier member.
    pub fn object<K>(
        members: impl IntoIterator<Item = (K, CanonicalValue)>,
    ) -> Result<Self, StorageError>
    where
        K: Into<String>,
    {
        let mut nodes = Vec::new();
        let mut object_members = Vec::new();
        for (key, value) in members {
            let child = append_arena(&mut nodes, &value);
            object_members.push((key.into(), child));
        }
        sort_and_check_members(&mut object_members)?;
        let root = push_node(&mut nodes, Node::Object(object_members));
        Ok(Self::from_document(nodes, root))
    }

    fn from_document(nodes: Vec<Node>, root: NodeId) -> Self {
        Self {
            document: Arc::new(Document { nodes, root }),
        }
    }

    pub(crate) fn root(&self) -> &Node {
        &self.document.nodes[self.document.root]
    }

    pub(crate) fn node(&self, id: NodeId) -> &Node {
        &self.document.nodes[id]
    }

    fn compare_canonical(&self, bytes: &[u8]) -> Comparison {
        let mut comparison = CompareSink {
            input: bytes,
            position: 0,
            #[cfg(debug_assertions)]
            emissions: 0,
        };
        let result = encode_document(&self.document, &mut comparison);
        Comparison {
            result,
            #[cfg(debug_assertions)]
            position: comparison.position,
            #[cfg(debug_assertions)]
            emissions: comparison.emissions,
        }
    }

    pub(crate) fn require_canonical(&self, bytes: &[u8]) -> Result<(), StorageError> {
        self.compare_canonical(bytes).result
    }

    /// Debug-only emission instrumentation for integration tests. This is not
    /// part of the stable public API and is absent from release builds.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn compare_canonical_emissions_for_test(
        &self,
        bytes: &[u8],
    ) -> (Result<(), StorageError>, usize, usize) {
        let comparison = self.compare_canonical(bytes);
        (comparison.result, comparison.emissions, comparison.position)
    }
}

impl<'a> CanonicalValueRef<'a> {
    pub(crate) fn new(document: &'a Document, id: NodeId) -> Self {
        match &document.nodes[id] {
            Node::Object(members) => Self::Object(CanonicalObjectRef {
                document,
                id,
                members,
            }),
            Node::Array(elements) => Self::Array(CanonicalArrayRef {
                document,
                id,
                elements,
            }),
            Node::String(string) => Self::String(string),
            Node::Bool(value) => Self::Bool(*value),
        }
    }

    pub fn as_object(&self) -> Option<CanonicalObjectRef<'a>> {
        match self {
            Self::Object(object) => Some(*object),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<CanonicalArrayRef<'a>> {
        match self {
            Self::Array(array) => Some(*array),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&'a str> {
        match self {
            Self::String(string) => Some(string),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// Looks up an object member, returning `None` for other value kinds or an
    /// absent key.
    pub fn get(&self, key: &str) -> Option<CanonicalValueRef<'a>> {
        self.as_object()?.get(key)
    }

    /// Gets an array element, returning `None` for other value kinds or an
    /// out-of-bounds index.
    pub fn at(&self, index: usize) -> Option<CanonicalValueRef<'a>> {
        self.as_array()?.get(index)
    }

    /// Encodes this borrowed subtree as a standalone canonical document,
    /// including the final LF. Indentation inside an enclosing wrapper never
    /// leaks into the standalone bytes. Crate-internal: transfer decode uses
    /// it to recover an embedded event's exact standalone identity from the
    /// wrapper's existing arena, without re-parsing or recursive rebuilds.
    pub(crate) fn standalone_bytes(&self) -> Vec<u8> {
        let mut output = Vec::new();
        let mut sink = VecSink(&mut output);
        let result = match self {
            Self::Object(object) => encode_subtree(object.document, object.id, &mut sink),
            Self::Array(array) => encode_subtree(array.document, array.id, &mut sink),
            Self::String(string) => {
                encode_string(string, &mut sink).and_then(|()| sink.emit(b"\n"))
            }
            Self::Bool(value) => sink.emit(if *value { b"true\n" } else { b"false\n" }),
        };
        match result {
            Ok(()) => output,
            Err(_) => unreachable!("writing canonical JSON to a Vec cannot fail"),
        }
    }
}

impl<'a> CanonicalObjectRef<'a> {
    /// Looks up a decoded key without exposing its arena index.
    pub fn get(&self, key: &str) -> Option<CanonicalValueRef<'a>> {
        let index = self
            .members
            .binary_search_by(|(candidate, _)| candidate.as_str().cmp(key))
            .ok()?;
        Some(CanonicalValueRef::new(self.document, self.members[index].1))
    }

    pub fn iter(
        &self,
    ) -> impl DoubleEndedIterator<Item = (&'a str, CanonicalValueRef<'a>)> + ExactSizeIterator + 'a
    {
        let document = self.document;
        let members = self.members;
        members
            .iter()
            .map(move |(key, id)| (key.as_str(), CanonicalValueRef::new(document, *id)))
    }

    pub fn len(&self) -> usize {
        self.members.len()
    }

    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }
}

impl<'a> CanonicalArrayRef<'a> {
    /// Returns an element or `None` when `index` is out of bounds.
    pub fn get(&self, index: usize) -> Option<CanonicalValueRef<'a>> {
        let id = *self.elements.get(index)?;
        Some(CanonicalValueRef::new(self.document, id))
    }

    pub fn iter(
        &self,
    ) -> impl DoubleEndedIterator<Item = CanonicalValueRef<'a>> + ExactSizeIterator + 'a {
        let document = self.document;
        let elements = self.elements;
        elements
            .iter()
            .map(move |id| CanonicalValueRef::new(document, *id))
    }

    pub fn len(&self) -> usize {
        self.elements.len()
    }

    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }
}

impl From<&str> for CanonicalValue {
    fn from(value: &str) -> Self {
        Self::string(value)
    }
}

impl From<String> for CanonicalValue {
    fn from(value: String) -> Self {
        Self::string(value)
    }
}

impl From<bool> for CanonicalValue {
    fn from(value: bool) -> Self {
        Self::boolean(value)
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::InvalidData(message.into())
}

fn push_node(nodes: &mut Vec<Node>, node: Node) -> NodeId {
    let id = nodes.len();
    nodes.push(node);
    id
}

fn append_arena(nodes: &mut Vec<Node>, value: &CanonicalValue) -> NodeId {
    let offset = nodes.len();
    nodes.extend(value.document.nodes.iter().map(|node| {
        match node {
            Node::Object(members) => Node::Object(
                members
                    .iter()
                    .map(|(key, child)| (key.clone(), child + offset))
                    .collect(),
            ),
            Node::Array(elements) => {
                Node::Array(elements.iter().map(|child| child + offset).collect())
            }
            Node::String(string) => Node::String(string.clone()),
            Node::Bool(value) => Node::Bool(*value),
        }
    }));
    value.document.root + offset
}

fn sort_and_check_members(members: &mut [(String, NodeId)]) -> Result<(), StorageError> {
    // UTF-8 has the same lexicographic ordering as Unicode scalar values, so
    // str's byte-wise ordering is exactly code-point ordering (not UTF-16).
    members.sort_by(|left, right| left.0.cmp(&right.0));
    if let Some(pair) = members.windows(2).find(|pair| pair[0].0 == pair[1].0) {
        return Err(invalid(format!("duplicate object key {:?}", pair[0].0)));
    }
    Ok(())
}

trait Sink {
    fn emit(&mut self, bytes: &[u8]) -> Result<(), StorageError>;

    fn finish(&self) -> Result<(), StorageError> {
        Ok(())
    }
}

struct VecSink<'a>(&'a mut Vec<u8>);

impl Sink for VecSink<'_> {
    fn emit(&mut self, bytes: &[u8]) -> Result<(), StorageError> {
        self.0.extend_from_slice(bytes);
        Ok(())
    }
}

struct CompareSink<'a> {
    input: &'a [u8],
    position: usize,
    #[cfg(debug_assertions)]
    emissions: usize,
}

impl Sink for CompareSink<'_> {
    fn emit(&mut self, expected: &[u8]) -> Result<(), StorageError> {
        #[cfg(debug_assertions)]
        {
            self.emissions += 1;
        }
        let available = self.input.len().saturating_sub(self.position);
        let compared = available.min(expected.len());
        let mismatch = expected[..compared]
            .iter()
            .zip(&self.input[self.position..self.position + compared])
            .position(|(left, right)| left != right)
            .unwrap_or(compared);
        if mismatch != expected.len() {
            self.position += mismatch;
            return Err(invalid(format!(
                "noncanonical JSON at byte {}",
                self.position
            )));
        }
        self.position += compared;
        Ok(())
    }

    fn finish(&self) -> Result<(), StorageError> {
        if self.position == self.input.len() {
            Ok(())
        } else {
            Err(invalid(format!(
                "noncanonical JSON at byte {}",
                self.position
            )))
        }
    }
}

enum EncodeTask<'a> {
    Value(NodeId, usize),
    String(&'a str),
    Indent(usize),
    Bytes(&'static [u8]),
}

fn encode_document(document: &Document, sink: &mut dyn Sink) -> Result<(), StorageError> {
    encode_subtree(document, document.root, sink)
}

/// Encodes the subtree rooted at `root` as a standalone canonical document,
/// including the final LF.
fn encode_subtree(
    document: &Document,
    root: NodeId,
    sink: &mut dyn Sink,
) -> Result<(), StorageError> {
    let mut stack = vec![EncodeTask::Value(root, 1)];
    while let Some(task) = stack.pop() {
        match task {
            EncodeTask::Value(id, depth) => match &document.nodes[id] {
                Node::Bool(value) => sink.emit(if *value { b"true" } else { b"false" })?,
                Node::String(string) => encode_string(string, sink)?,
                Node::Object(members) if members.is_empty() => sink.emit(b"{}")?,
                Node::Array(elements) if elements.is_empty() => sink.emit(b"[]")?,
                Node::Object(members) => {
                    sink.emit(b"{\n")?;
                    stack.push(EncodeTask::Bytes(b"}"));
                    stack.push(EncodeTask::Indent(depth - 1));
                    stack.push(EncodeTask::Bytes(b"\n"));
                    for (index, (key, child)) in members.iter().enumerate().rev() {
                        stack.push(EncodeTask::Value(*child, depth + 1));
                        stack.push(EncodeTask::Bytes(b": "));
                        stack.push(EncodeTask::String(key));
                        stack.push(EncodeTask::Indent(depth));
                        if index != 0 {
                            stack.push(EncodeTask::Bytes(b",\n"));
                        }
                    }
                }
                Node::Array(elements) => {
                    sink.emit(b"[\n")?;
                    stack.push(EncodeTask::Bytes(b"]"));
                    stack.push(EncodeTask::Indent(depth - 1));
                    stack.push(EncodeTask::Bytes(b"\n"));
                    for (index, child) in elements.iter().enumerate().rev() {
                        stack.push(EncodeTask::Value(*child, depth + 1));
                        stack.push(EncodeTask::Indent(depth));
                        if index != 0 {
                            stack.push(EncodeTask::Bytes(b",\n"));
                        }
                    }
                }
            },
            EncodeTask::String(string) => encode_string(string, sink)?,
            EncodeTask::Indent(depth) => emit_indent(sink, depth)?,
            EncodeTask::Bytes(bytes) => sink.emit(bytes)?,
        }
    }
    sink.emit(b"\n")?;
    sink.finish()
}

fn emit_indent(sink: &mut dyn Sink, depth: usize) -> Result<(), StorageError> {
    const SPACES: [u8; 64] = [b' '; 64];
    let mut remaining = depth;
    while remaining >= SPACES.len() / 2 {
        sink.emit(&SPACES)?;
        remaining -= SPACES.len() / 2;
    }
    if remaining != 0 {
        sink.emit(&SPACES[..remaining * 2])?;
    }
    Ok(())
}

fn encode_string(string: &str, sink: &mut dyn Sink) -> Result<(), StorageError> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    sink.emit(b"\"")?;
    let mut segment_start = 0;
    for (index, character) in string.char_indices() {
        let short_escape: Option<&[u8]> = match character {
            '"' => Some(b"\\\""),
            '\\' => Some(b"\\\\"),
            '\u{08}' => Some(b"\\b"),
            '\u{09}' => Some(b"\\t"),
            '\u{0a}' => Some(b"\\n"),
            '\u{0c}' => Some(b"\\f"),
            '\u{0d}' => Some(b"\\r"),
            _ => None,
        };
        if let Some(escape) = short_escape {
            sink.emit(&string.as_bytes()[segment_start..index])?;
            sink.emit(escape)?;
            segment_start = index + character.len_utf8();
        } else if character <= '\u{1f}' {
            sink.emit(&string.as_bytes()[segment_start..index])?;
            let code = character as u32;
            let escape = [
                b'\\',
                b'u',
                b'0',
                b'0',
                HEX[((code >> 4) & 0x0f) as usize],
                HEX[(code & 0x0f) as usize],
            ];
            sink.emit(&escape)?;
            segment_start = index + character.len_utf8();
        }
    }
    sink.emit(&string.as_bytes()[segment_start..])?;
    sink.emit(b"\"")
}

struct Parser<'a> {
    input: &'a [u8],
    position: usize,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ObjectState {
    FirstKeyOrEnd,
    KeyRequired,
    Colon,
    Value,
    CommaOrEnd,
}

struct ObjectFrame {
    members: Vec<(String, NodeId)>,
    pending_key: Option<String>,
    state: ObjectState,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ArrayState {
    FirstValueOrEnd,
    ValueRequired,
    CommaOrEnd,
}

struct ArrayFrame {
    elements: Vec<NodeId>,
    state: ArrayState,
}

enum Frame {
    Object(ObjectFrame),
    Array(ArrayFrame),
}

enum FrameAction {
    Continue,
    Close,
}

fn parse(bytes: &[u8]) -> Result<Document, StorageError> {
    std::str::from_utf8(bytes).map_err(|_| invalid("JSON is not valid UTF-8"))?;
    let mut parser = Parser {
        input: bytes,
        position: 0,
    };
    let mut nodes = Vec::new();
    let mut stack: Vec<Frame> = Vec::new();
    let mut completed = None;

    loop {
        if let Some(id) = completed.take() {
            match stack.last_mut() {
                Some(Frame::Object(frame)) => {
                    let key = frame
                        .pending_key
                        .take()
                        .ok_or_else(|| invalid("object value has no key"))?;
                    frame.members.push((key, id));
                    frame.state = ObjectState::CommaOrEnd;
                }
                Some(Frame::Array(frame)) => {
                    frame.elements.push(id);
                    frame.state = ArrayState::CommaOrEnd;
                }
                None => {
                    parser.skip_whitespace();
                    if parser.position != parser.input.len() {
                        return Err(invalid(format!(
                            "trailing JSON data at byte {}",
                            parser.position
                        )));
                    }
                    return Ok(Document { nodes, root: id });
                }
            }
            continue;
        }

        let expecting_value = match stack.last() {
            Some(Frame::Object(frame)) => frame.state == ObjectState::Value,
            Some(Frame::Array(frame)) => frame.state == ArrayState::ValueRequired,
            None => true,
        };
        if expecting_value {
            start_value(&mut parser, &mut stack, &mut nodes, &mut completed)?;
            continue;
        }

        let action = match stack.last_mut() {
            Some(Frame::Object(frame)) => match frame.state {
                ObjectState::FirstKeyOrEnd | ObjectState::KeyRequired => {
                    parser.skip_whitespace();
                    if frame.state == ObjectState::FirstKeyOrEnd && parser.consume_byte(b'}') {
                        FrameAction::Close
                    } else {
                        let key = parser.parse_string()?;
                        frame.pending_key = Some(key);
                        frame.state = ObjectState::Colon;
                        FrameAction::Continue
                    }
                }
                ObjectState::Colon => {
                    parser.skip_whitespace();
                    if !parser.consume_byte(b':') {
                        return Err(invalid(format!("expected ':' at byte {}", parser.position)));
                    }
                    frame.state = ObjectState::Value;
                    FrameAction::Continue
                }
                ObjectState::CommaOrEnd => {
                    parser.skip_whitespace();
                    if parser.consume_byte(b',') {
                        frame.state = ObjectState::KeyRequired;
                        FrameAction::Continue
                    } else if parser.consume_byte(b'}') {
                        FrameAction::Close
                    } else {
                        return Err(invalid(format!(
                            "expected ',' or '}}' at byte {}",
                            parser.position
                        )));
                    }
                }
                ObjectState::Value => {
                    return Err(invalid("invalid object parser state"));
                }
            },
            Some(Frame::Array(frame)) => match frame.state {
                ArrayState::FirstValueOrEnd => {
                    parser.skip_whitespace();
                    if parser.consume_byte(b']') {
                        FrameAction::Close
                    } else {
                        frame.state = ArrayState::ValueRequired;
                        FrameAction::Continue
                    }
                }
                ArrayState::CommaOrEnd => {
                    parser.skip_whitespace();
                    if parser.consume_byte(b',') {
                        frame.state = ArrayState::ValueRequired;
                        FrameAction::Continue
                    } else if parser.consume_byte(b']') {
                        FrameAction::Close
                    } else {
                        return Err(invalid(format!(
                            "expected ',' or ']' at byte {}",
                            parser.position
                        )));
                    }
                }
                ArrayState::ValueRequired => {
                    return Err(invalid("invalid array parser state"));
                }
            },
            None => return Err(invalid("invalid root parser state")),
        };

        if matches!(action, FrameAction::Close) {
            let frame = stack
                .pop()
                .ok_or_else(|| invalid("missing container parser frame"))?;
            let id = match frame {
                Frame::Object(mut frame) => {
                    sort_and_check_members(&mut frame.members)?;
                    push_node(&mut nodes, Node::Object(frame.members))
                }
                Frame::Array(frame) => push_node(&mut nodes, Node::Array(frame.elements)),
            };
            completed = Some(id);
        }
    }
}

fn start_value(
    parser: &mut Parser<'_>,
    stack: &mut Vec<Frame>,
    nodes: &mut Vec<Node>,
    completed: &mut Option<NodeId>,
) -> Result<(), StorageError> {
    parser.skip_whitespace();
    match parser.peek() {
        Some(b'{') => {
            parser.position += 1;
            stack.push(Frame::Object(ObjectFrame {
                members: Vec::new(),
                pending_key: None,
                state: ObjectState::FirstKeyOrEnd,
            }));
        }
        Some(b'[') => {
            parser.position += 1;
            stack.push(Frame::Array(ArrayFrame {
                elements: Vec::new(),
                state: ArrayState::FirstValueOrEnd,
            }));
        }
        Some(b'"') => {
            let string = parser.parse_string()?;
            *completed = Some(push_node(nodes, Node::String(string)));
        }
        Some(b't') => {
            parser.consume_literal(b"true")?;
            *completed = Some(push_node(nodes, Node::Bool(true)));
        }
        Some(b'f') => {
            parser.consume_literal(b"false")?;
            *completed = Some(push_node(nodes, Node::Bool(false)));
        }
        Some(b'n') | Some(b'-') | Some(b'0'..=b'9') => {
            return Err(invalid(format!(
                "numbers and null are not allowed at byte {}",
                parser.position
            )));
        }
        _ => {
            return Err(invalid(format!(
                "expected a restricted JSON value at byte {}",
                parser.position
            )));
        }
    }
    Ok(())
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.input.get(self.position).copied()
    }

    fn consume_byte(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn consume_literal(&mut self, literal: &[u8]) -> Result<(), StorageError> {
        let end = self.position + literal.len();
        if self.input.get(self.position..end) == Some(literal) {
            self.position = end;
            Ok(())
        } else {
            Err(invalid(format!(
                "invalid JSON literal at byte {}",
                self.position
            )))
        }
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.position += 1;
        }
    }

    fn parse_string(&mut self) -> Result<String, StorageError> {
        if !self.consume_byte(b'"') {
            return Err(invalid(format!(
                "expected a string at byte {}",
                self.position
            )));
        }
        let mut output = String::new();
        let mut segment_start = self.position;
        loop {
            match self.peek() {
                Some(b'"') => {
                    self.push_segment(&mut output, segment_start, self.position)?;
                    self.position += 1;
                    return Ok(output);
                }
                Some(b'\\') => {
                    self.push_segment(&mut output, segment_start, self.position)?;
                    self.position += 1;
                    let escape = self.peek().ok_or_else(|| {
                        invalid(format!("unterminated escape at byte {}", self.position))
                    })?;
                    self.position += 1;
                    match escape {
                        b'"' => output.push('"'),
                        b'\\' => output.push('\\'),
                        b'/' => output.push('/'),
                        b'b' => output.push('\u{08}'),
                        b'f' => output.push('\u{0c}'),
                        b'n' => output.push('\n'),
                        b'r' => output.push('\r'),
                        b't' => output.push('\t'),
                        b'u' => {
                            let first = self.parse_hex_quad()?;
                            let code = if (0xd800..=0xdbff).contains(&first) {
                                if !self.consume_byte(b'\\') || !self.consume_byte(b'u') {
                                    return Err(invalid(format!(
                                        "high surrogate without low surrogate at byte {}",
                                        self.position
                                    )));
                                }
                                let second = self.parse_hex_quad()?;
                                if !(0xdc00..=0xdfff).contains(&second) {
                                    return Err(invalid(format!(
                                        "invalid low surrogate at byte {}",
                                        self.position
                                    )));
                                }
                                0x10000
                                    + (((first as u32 - 0xd800) << 10) | (second as u32 - 0xdc00))
                            } else if (0xdc00..=0xdfff).contains(&first) {
                                return Err(invalid(format!(
                                    "unpaired low surrogate at byte {}",
                                    self.position
                                )));
                            } else {
                                first as u32
                            };
                            let character = char::from_u32(code).ok_or_else(|| {
                                invalid(format!("invalid Unicode escape at byte {}", self.position))
                            })?;
                            output.push(character);
                        }
                        _ => {
                            return Err(invalid(format!(
                                "invalid JSON escape at byte {}",
                                self.position - 1
                            )));
                        }
                    }
                    segment_start = self.position;
                }
                Some(0x00..=0x1f) => {
                    return Err(invalid(format!(
                        "unescaped control character at byte {}",
                        self.position
                    )));
                }
                Some(_) => self.position += 1,
                None => {
                    return Err(invalid(format!(
                        "unterminated string at byte {}",
                        self.position
                    )));
                }
            }
        }
    }

    fn push_segment(
        &self,
        output: &mut String,
        start: usize,
        end: usize,
    ) -> Result<(), StorageError> {
        let segment = std::str::from_utf8(&self.input[start..end])
            .map_err(|_| invalid("JSON string is not valid UTF-8"))?;
        output.push_str(segment);
        Ok(())
    }

    fn parse_hex_quad(&mut self) -> Result<u16, StorageError> {
        let mut value = 0u16;
        for _ in 0..4 {
            let digit = self.peek().and_then(hex_value).ok_or_else(|| {
                invalid(format!("invalid Unicode escape at byte {}", self.position))
            })?;
            value = (value << 4) | digit as u16;
            self.position += 1;
        }
        Ok(value)
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
