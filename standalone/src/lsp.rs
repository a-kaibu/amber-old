mod document;

use crate::ir::{Answer, Program};
use crate::{analysis, format, proof, seed};
use document::{Document, Documents, Position, Snapshot, SymbolCache, TextRange};
use serde_json::{Value as Json, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;

const MAX_MESSAGE: usize = 16 * 1024 * 1024;
const MAX_HEADER: usize = 8 * 1024;

pub fn run() -> Answer<bool> {
    let mut input = BufReader::new(io::stdin().lock());
    let mut output = io::stdout().lock();
    let mut server = Server {
        compiler: seed::compiler()?,
        documents: Documents::new(),
        symbols: SymbolCache::default(),
        proofs: proof::SessionProofs::default(),
        initialized: false,
        shutdown: false,
    };
    while let Some(bytes) = read_message(&mut input)? {
        match serde_json::from_slice(&bytes) {
            Ok(message) => {
                if let Some(success) = server.handle(&message, &mut output)? {
                    return Ok(success);
                }
            }
            Err(_) => send_error(&mut output, &Json::Null, -32700, "Invalid JSON")?,
        }
    }
    Ok(true)
}

struct Server {
    compiler: Program,
    documents: Documents,
    symbols: SymbolCache,
    proofs: proof::SessionProofs,
    initialized: bool,
    shutdown: bool,
}

impl Server {
    fn handle(&mut self, message: &Json, output: &mut impl Write) -> Answer<Option<bool>> {
        let id = message.get("id");
        let Some(method) = message["method"]
            .as_str()
            .filter(|_| message["jsonrpc"] == "2.0")
        else {
            send_error(output, id.unwrap_or(&Json::Null), -32600, "Invalid request")?;
            return Ok(None);
        };
        let params = &message["params"];
        if let Some(id) = id {
            let result = match method {
                "initialize" if !self.initialized => {
                    self.initialized = true;
                    json!({
                        "capabilities": {
                            "positionEncoding": "utf-16",
                            "textDocumentSync": {"openClose": true, "change": 1},
                            "hoverProvider": true,
                            "definitionProvider": true,
                            "documentFormattingProvider": true,
                            "documentSymbolProvider": true,
                        },
                        "serverInfo": {"name": "Amber"},
                    })
                }
                _ if !self.initialized => {
                    send_error(output, id, -32002, "Server is not initialized")?;
                    return Ok(None);
                }
                _ if self.shutdown || method == "initialize" => {
                    send_error(output, id, -32600, "Invalid server state")?;
                    return Ok(None);
                }
                "shutdown" => {
                    self.shutdown = true;
                    Json::Null
                }
                "textDocument/hover" | "textDocument/definition" => {
                    let position = serde_json::from_value::<Position>(params["position"].clone());
                    let (Some(uri), Ok(position)) = (uri(params), position) else {
                        send_error(output, id, -32602, "Expected a document and position")?;
                        return Ok(None);
                    };
                    self.symbol(uri, position, method == "textDocument/definition")
                        .unwrap_or(Json::Null)
                }
                "textDocument/formatting" => {
                    let Some(uri) = uri(params) else {
                        send_error(output, id, -32602, "Expected a document")?;
                        return Ok(None);
                    };
                    match self.format(uri) {
                        Ok(edits) => edits,
                        Err(error) => {
                            send_error(output, id, -32803, &error)?;
                            return Ok(None);
                        }
                    }
                }
                "textDocument/documentSymbol" => {
                    let Some(uri) = uri(params) else {
                        send_error(output, id, -32602, "Expected a document")?;
                        return Ok(None);
                    };
                    self.outline(uri).unwrap_or(Json::Null)
                }
                _ => {
                    send_error(output, id, -32601, "Method not found")?;
                    return Ok(None);
                }
            };
            send(
                output,
                json!({"jsonrpc": "2.0", "id": id, "result": result}),
            )?;
        } else if method == "exit" {
            return Ok(Some(self.shutdown));
        } else if self.initialized && !self.shutdown {
            self.notification(method, params, output)?;
        }
        Ok(None)
    }

    fn notification(&mut self, method: &str, params: &Json, output: &mut impl Write) -> Answer<()> {
        let Some(uri) = uri(params) else {
            return Ok(());
        };
        match method {
            "textDocument/didOpen" => {
                let data = &params["textDocument"];
                let (Some(path), Some(text), Some(version)) = (
                    document::uri_path(uri),
                    data["text"].as_str(),
                    data["version"].as_i64(),
                ) else {
                    return Ok(());
                };
                self.documents.insert(
                    uri.to_owned(),
                    Document {
                        path,
                        text: text.into(),
                        version,
                    },
                );
            }
            "textDocument/didChange" => {
                let Some(document) = self.documents.get_mut(uri) else {
                    return Ok(());
                };
                let version = params["textDocument"]["version"].as_i64();
                let change = params["contentChanges"]
                    .as_array()
                    .and_then(|changes| changes.last());
                let Some(version) = version.filter(|version| *version > document.version) else {
                    return Ok(());
                };
                let Some(text) = change
                    .filter(|change| change.get("range").is_none())
                    .and_then(|change| change["text"].as_str())
                else {
                    return Ok(());
                };
                document.version = version;
                text.clone_into(&mut document.text);
            }
            "textDocument/didClose" => {
                if let Some(closed) = self.documents.remove(uri) {
                    publish(output, uri, None, &[])?;
                    let context = document::context(&closed.path);
                    if let Some(remaining) = self
                        .documents
                        .iter()
                        .find(|(_, document)| document::context(&document.path) == context)
                        .map(|(uri, _)| uri.clone())
                    {
                        return self.diagnose(&remaining, output);
                    }
                }
                return Ok(());
            }
            _ => return Ok(()),
        }
        self.diagnose(uri, output)
    }

    fn symbol(&mut self, uri: &str, position: Position, definition: bool) -> Option<Json> {
        let document = self.documents.get(uri)?;
        let snapshot = Snapshot::read(document, &self.documents).ok()?;
        let api = self
            .symbols
            .get(&self.compiler, &snapshot.source, &mut |input| {
                self.proofs.solve(input)
            })?;
        snapshot.symbol(api, document, position, definition)
    }

    fn outline(&mut self, uri: &str) -> Option<Json> {
        let document = self.documents.get(uri)?;
        let snapshot = Snapshot::read(document, &self.documents).ok()?;
        let api = self
            .symbols
            .get(&self.compiler, &snapshot.source, &mut |input| {
                self.proofs.solve(input)
            })?;
        Some(snapshot.outline(api, document))
    }

    fn format(&self, uri: &str) -> Answer<Json> {
        let Some(document) = self.documents.get(uri) else {
            return Ok(json!([]));
        };
        let formatted = format::text(&document.text)?;
        if formatted == document.text {
            return Ok(json!([]));
        }
        Ok(json!([{
            "range": TextRange::whole(&document.text),
            "newText": formatted,
        }]))
    }

    fn diagnose(&mut self, uri: &str, output: &mut impl Write) -> Answer<()> {
        let Some(document) = self.documents.get(uri) else {
            return Ok(());
        };
        let context = document::context(&document.path);
        let diagnostic = match Snapshot::read(document, &self.documents) {
            Ok(snapshot) => {
                let mut verify = || {
                    proof::verify_source(&self.compiler, &snapshot.source, &mut |input| {
                        self.proofs.solve(input)
                    })
                };
                let result = if snapshot.tests {
                    verify()
                } else {
                    analysis::verify_source(&self.compiler, &snapshot.source, verify)
                };
                result
                    .err()
                    .map(|error| self.locate(document, &snapshot, &error))
            }
            Err(error) => Some((
                document.path.clone(),
                format_diagnostic(&error, TextRange::default()),
            )),
        };
        for (target, document) in &self.documents {
            if document::context(&document.path) == context {
                let diagnostics = diagnostic
                    .as_ref()
                    .filter(|(path, _)| *path == document.path)
                    .map_or(&[][..], |(_, diagnostic)| std::slice::from_ref(diagnostic));
                publish(output, target, Some(document.version), diagnostics)?;
            }
        }
        Ok(())
    }

    fn locate(&self, document: &Document, snapshot: &Snapshot, error: &str) -> (PathBuf, Json) {
        let diagnostic = analysis::diagnostic(error);
        let location = diagnostic.byte.and_then(|byte| snapshot.position(byte));
        match location {
            Some((path, range))
                if self
                    .documents
                    .values()
                    .any(|document| document.path == path) =>
            {
                (path.to_owned(), format_diagnostic(error, range))
            }
            Some((path, _)) => {
                let message = format!("{}\n{}", path.display(), diagnostic.message);
                (
                    document.path.clone(),
                    format_diagnostic(&message, TextRange::default()),
                )
            }
            None => (
                document.path.clone(),
                format_diagnostic(error, TextRange::default()),
            ),
        }
    }
}

fn uri(params: &Json) -> Option<&str> {
    params["textDocument"]["uri"].as_str()
}

fn format_diagnostic(error: &str, range: TextRange) -> Json {
    let diagnostic = analysis::diagnostic(error);
    let mut result =
        json!({"range": range, "severity": 1, "source": "amber", "message": diagnostic.message});
    if let Some(code) = diagnostic.code {
        result["code"] = json!(code);
    }
    if let Some(model) = diagnostic.counterexample {
        result["data"] = json!({"counterexample": model});
    }
    result
}

fn publish(
    output: &mut impl Write,
    uri: &str,
    version: Option<i64>,
    diagnostics: &[Json],
) -> Answer<()> {
    let mut params = json!({"uri": uri, "diagnostics": diagnostics});
    if let Some(version) = version {
        params["version"] = json!(version);
    }
    send(
        output,
        json!({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": params}),
    )
}

fn send_error(output: &mut impl Write, id: &Json, code: i32, message: &str) -> Answer<()> {
    send(
        output,
        json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
    )
}

fn send(output: &mut impl Write, message: Json) -> Answer<()> {
    let body = serde_json::to_vec(&message).map_err(|error| error.to_string())?;
    write!(output, "Content-Length: {}\r\n\r\n", body.len())
        .and_then(|_| output.write_all(&body))
        .and_then(|_| output.flush())
        .map_err(|error| error.to_string())
}

fn read_message(input: &mut impl BufRead) -> Answer<Option<Vec<u8>>> {
    let mut length = None;
    let mut consumed = 0;
    loop {
        let mut line = Vec::new();
        let count = (&mut *input)
            .take((MAX_HEADER - consumed + 1) as u64)
            .read_until(b'\n', &mut line)
            .map_err(|error| error.to_string())?;
        if count == 0 && consumed == 0 {
            return Ok(None);
        }
        consumed += count;
        if consumed > MAX_HEADER || !line.ends_with(b"\r\n") {
            return Err("invalid Amber language server message header".into());
        }
        if line == b"\r\n" {
            break;
        }
        let line = str::from_utf8(&line).map_err(|_| "invalid UTF-8 message header")?;
        let (field, value) = line.split_once(':').ok_or("invalid message header field")?;
        if field.eq_ignore_ascii_case("Content-Length") {
            if length.is_some() {
                return Err("duplicate message length".into());
            }
            length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| "invalid message length")?,
            );
        }
    }
    let length = length
        .filter(|length| *length <= MAX_MESSAGE)
        .ok_or("missing or excessive message length")?;
    let mut bytes = vec![0; length];
    input
        .read_exact(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(Some(bytes))
}
