//! Fold tool activity into one expandable section per conversation turn.
//! The transcript locates each section; live scrubbed tool cards supply its
//! expanded details. Expansion changes only rendering.

use std::{collections::{HashMap, HashSet}, ops::Range, path::Path};

use ratatui::{style::{Modifier, Style}, text::{Line, Span}};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use sha2::{Digest, Sha256};

use crate::{markdown, theme};
use super::transcript_roles::{self, Speaker};
use super::tool_cards::{Outcome, ToolCard};

pub(super) const SHELL_PREFIX: &str = "\u{001e}DOXA_LOCAL_SHELL:";
pub(super) const REASONING_PREFIX: &str = "\u{001e}DOXA_REASONING:";
pub(super) const ERROR_PREFIX: &str = "\u{001e}DOXA_ERROR:";
pub(crate) const TOOL_ID_PREFIX: &str = "\u{001f}DOXA_TOOL_ID:";
pub(crate) const RESTORED_TOOL_PREFIX: &str = "\u{001e}DOXA_RESTORED_TOOL:";

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum FoldKey {
    Section(usize),
    Tool(String),
    /// A long input or result inside an open call, by call ID and label.
    Detail(String, &'static str),
}

/// An open call shows an input or result of up to this many rows at once. A
/// longer one gets a fold of its own.
const LONG_DETAIL_ROWS: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Section {
    pub index: FoldKey,
    pub line: usize,
    pub height: usize,
}

pub(super) const IMAGE_ROWS: u16 = 4;
const MAX_IMAGE_PLACEMENTS: usize = 32;
const MAX_IMAGE_RESERVED_ROWS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ImagePlacement {
    pub row: usize,
    pub source: String,
    pub alt: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MermaidPlacement { pub row: usize, pub key: String }

pub(super) const MAX_MERMAID_SOURCE: usize = 16 * 1024;

pub(super) fn mermaid_key(source: &str) -> String {
    format!("{:x}", Sha256::digest(source.as_bytes()))
}

/// The PNG cache is separate from the layout key: a source may have several
/// width-specific renders, and a renderer change must never reuse old pixels.
pub(super) fn mermaid_cache_key(source_hash: &str, renderer_identity: &str, width: u16) -> String {
    let mut digest = Sha256::new();
    digest.update(b"doxa-mermaid-png-v1\0");
    digest.update(source_hash.as_bytes());
    digest.update(b"\0");
    digest.update(renderer_identity.as_bytes());
    digest.update(width.to_be_bytes());
    format!("{:x}", digest.finalize())
}

fn fence_marker(line: &str) -> Option<(u8, usize, &str)> {
    let indent = line.bytes().take_while(|byte| *byte == b' ').count();
    if indent > 3 { return None; }
    let line = &line[indent..];
    let marker = *line.as_bytes().first()?;
    if marker != b'`' && marker != b'~' { return None; }
    let count = line.bytes().take_while(|byte| *byte == marker).count();
    (count >= 3).then_some((marker, count, &line[count..]))
}

fn standalone_mermaid(paragraphs: &[&str], start: usize) -> Option<(usize, String, String)> {
    let mut scanned=0;
    standalone_mermaid_with_work(paragraphs, start, &mut scanned)
}

fn standalone_mermaid_with_work(paragraphs: &[&str], start: usize, scanned: &mut usize) -> Option<(usize, String, String)> {
    let first = paragraphs.get(start)?.trim_matches('\n');
    let (marker, count, language) = fence_marker(first.lines().next()?)?;
    if !language.trim().eq_ignore_ascii_case("mermaid") { return None; }
    let mut raw = String::new();
    for (end, paragraph) in paragraphs.iter().enumerate().skip(start) {
        let paragraph = paragraph.trim_matches('\n');
        if !raw.is_empty() { raw.push_str("\n\n"); }
        raw.push_str(paragraph);
        *scanned = scanned.saturating_add(paragraph.len());
        if raw.len() > MAX_MERMAID_SOURCE + 128 { return None; }
        let lines: Vec<&str> = paragraph.lines().collect();
        let rest = if end == start { &lines[1..] } else { &lines[..] };
        let Some(last) = rest.last() else { continue; };
        let closing = |line: &str| fence_marker(line).is_some_and(|(kind, n, tail)|
            kind == marker && n >= count && tail.trim().is_empty());
        *scanned = scanned.saturating_add(paragraph.len());
        if rest[..rest.len() - 1].iter().any(|line| closing(line)) { return None; }
        if !closing(last) { continue; }
        *scanned = scanned.saturating_add(raw.len());
        let mut body_lines: Vec<_> = raw.lines().skip(1).collect();
        body_lines.pop();
        let body = body_lines.join("\n");
        if body.trim().is_empty() || body.len() > MAX_MERMAID_SOURCE { return None; }
        return Some((end, raw, body));
    }
    None
}

/// Complete, standalone fences only. The same parser drives scheduling and
/// layout, so an outer code fence never starts an unseen renderer job.
pub(super) fn mermaid_sources(source: &str) -> Vec<String> {
    mermaid_sources_with_work(source).0
}

fn mermaid_sources_with_work(source: &str) -> (Vec<String>, usize) {
    let paragraphs: Vec<_> = source.split("\n\n").collect();
    let mut found = Vec::new();
    let mut index = 0;
    let mut outer: Option<(u8, usize)> = None;
    let mut scanned = 0usize;
    while index < paragraphs.len() {
        let paragraph = paragraphs[index].trim_matches('\n');
        if outer.is_none() {
            if let Some((end, _, body)) = standalone_mermaid_with_work(&paragraphs, index, &mut scanned) {
                found.push(body);
                index = end + 1;
                continue;
            }
        }
        for line in paragraph.lines() {
            scanned = scanned.saturating_add(line.len());
            if let Some((kind, count, tail)) = fence_marker(line) {
                match outer {
                    Some((open, minimum)) if open == kind && count >= minimum && tail.trim().is_empty() => outer = None,
                    None => outer = Some((kind, count)),
                    _ => {}
                }
            }
        }
        index += 1;
    }
    (found, scanned)
}

enum Block<'a> {
    Prose(&'a str),
    Error(String),
    Message(super::transcript_messages::Message),
    Image { source: String, alt: String },
    Mermaid { raw: String, key: String },
    Shell(crate::shell::Result),
    Heading(&'a str),
    Tools(Vec<&'a str>),
    Reasoning { text: String, tokens: u64, streaming: bool, exact: bool },
}

struct InlineImage {
    range: Range<usize>,
    source: String,
    alt: String,
}

/// Pull exact source ranges from the Markdown parser. Only images directly in
/// an ordinary paragraph become previews. A linked image, list item, quote,
/// code fence or remote URL keeps the normal text/link renderer path, so
/// splitting the prose cannot reinterpret surrounding Markdown syntax.
fn inline_local_images(paragraph: &str, limit: usize) -> Vec<InlineImage> {
    let mut found = Vec::new();
    let mut depth: usize = 0;
    let mut in_paragraph = false;
    let mut image: Option<(usize, String, String)> = None;
    for (event, range) in Parser::new(paragraph).into_offset_iter() {
        match event {
            Event::Start(Tag::Paragraph) if depth == 0 => {
                in_paragraph = true;
                depth += 1;
            }
            Event::Start(Tag::Image { dest_url, .. }) if depth == 1 && in_paragraph => {
                let source = dest_url.to_string();
                if source.len() <= 4096 && !source.starts_with("//")
                    && !source.chars().any(char::is_control)
                    && Path::new(&source).is_absolute() {
                    image = Some((range.start, source, String::new()));
                }
                depth += 1;
            }
            Event::Start(_) => depth += 1,
            Event::End(TagEnd::Image) if depth == 2 && image.is_some() => {
                let (start, source, alt) = image.take().unwrap();
                if alt.len() <= 512 {
                    let alt = markdown::sanitize(&alt);
                    found.push(InlineImage {
                        range: start..range.end,
                        source,
                        alt: if alt.trim().is_empty() { "image".into() } else { alt },
                    });
                    if found.len() == limit { break; }
                }
                depth -= 1;
            }
            Event::End(TagEnd::Paragraph) if depth == 1 => {
                in_paragraph = false;
                depth -= 1;
            }
            Event::End(_) => depth = depth.saturating_sub(1),
            Event::Text(text) | Event::Code(text) if image.is_some() => {
                let alt = &mut image.as_mut().unwrap().2;
                if alt.len() <= 512 { alt.push_str(&text); }
            }
            Event::SoftBreak | Event::HardBreak if image.is_some() => {
                image.as_mut().unwrap().2.push(' ');
            }
            _ => {}
        }
    }
    found
}

fn reasoning_block(paragraph: &str) -> Option<Block<'_>> {
    let data: serde_json::Value = serde_json::from_str(paragraph.strip_prefix(REASONING_PREFIX)?).ok()?;
    Some(Block::Reasoning {
        text: data.get("text")?.as_str()?.to_owned(),
        tokens: data.get("tokens")?.as_u64()?,
        streaming: data.get("streaming")?.as_bool()?,
        exact: data.get("exact").and_then(|value| value.as_bool()).unwrap_or(false),
    })
}

fn is_tool_row(paragraph: &str) -> bool {
    let paragraph = paragraph.split_once(RESTORED_TOOL_PREFIX).map_or(paragraph, |(display, _)| display);
    let paragraph = paragraph.split_once(TOOL_ID_PREFIX).map_or(paragraph, |(display, _)| display);
    if paragraph.contains('\n') { return false; }
    let Some(row) = paragraph.strip_prefix("Tool: ") else {
        return paragraph.starts_with("[Tool: ") && paragraph.ends_with(']');
    };
    [" started", " finished", " failed"].iter().any(|status| row.contains(status))
}

/// A row's tool name and state. A row is `name state`, an optional duration,
/// then ` · ` and the call's input or output. The output can contain any state
/// word, and so can a name with spaces, so the last one before ` · ` counts.
fn tool_state(row: &str) -> (&str, Outcome) {
    let row = row.split_once(RESTORED_TOOL_PREFIX).map_or(row, |(display, _)| display);
    let row = row.split_once(TOOL_ID_PREFIX).map_or(row, |(display, _)| display);
    let row = row.strip_prefix("Tool: ").or_else(|| row.strip_prefix("[Tool: "))
        .unwrap_or("Tool");
    let head = row.split_once(" · ").map_or(row, |(head, _)| head);
    [(" started", Outcome::Running), (" finished", Outcome::Succeeded), (" failed", Outcome::Failed)]
        .into_iter().filter_map(|(word, outcome)| head.rfind(word).map(|at| (at, outcome)))
        .max_by_key(|(at, _)| *at)
        .map_or_else(|| (row.trim_end_matches(']'), Outcome::Running), |(at, outcome)| (&row[..at], outcome))
}

fn tool_name(row: &str) -> &str { tool_state(row).0 }

/// Group start, summary and streamed detail rows by their persisted call ID, so
/// opening one call never opens its neighbours.
fn group_calls<'a>(tools: Vec<&'a str>, section: &FoldKey) -> Vec<(String, Vec<&'a str>)> {
    let mut calls: Vec<(String, Vec<&str>)> = Vec::new();
    let mut known: HashMap<String, usize> = HashMap::new();
    for row in tools {
        let (display, id) = tool_identity(row);
        let id = id.unwrap_or_else(|| {
            let (name, outcome) = tool_state(row);
            if outcome != Outcome::Running && !display.starts_with("[Tool: ") {
                if let Some((key, _)) = calls.iter().rev().find(|(_, rows)| tool_name(rows[0]) == name) {
                    return key.clone();
                }
            }
            format!("legacy:{section:?}:{}", calls.len())
        });
        if let Some(at) = known.get(&id) { calls[*at].1.push(row); }
        else { known.insert(id.clone(), calls.len()); calls.push((id, vec![row])); }
    }
    calls
}

/// The live card knows best. A restored call, or one whose card was dropped,
/// takes its state from the newest transcript row that has a result.
fn call_outcome(card: Option<&ToolCard>, rows: &[&str]) -> Outcome {
    card.map(ToolCard::outcome).filter(|outcome| *outcome != Outcome::Running).unwrap_or_else(|| rows.iter().rev()
        .map(|row| tool_state(row).1).find(|outcome| *outcome != Outcome::Running).unwrap_or(Outcome::Running))
}

/// The accent used for other selected rows is too close to the failure red, so
/// a selected call keeps its colour and gets a background instead.
fn outcome_style(outcome: Outcome, selected: bool) -> Style {
    let style = Style::default().fg(outcome.color());
    if selected { style.bg(theme::HIGHLIGHT).add_modifier(Modifier::BOLD) } else { style }
}

fn display_tool_name(name: &str) -> String {
    name.replace("\\_", "_")
}

fn tool_identity(row: &str) -> (&str, Option<String>) {
    let row = row.split_once(RESTORED_TOOL_PREFIX).map_or(row, |(display, _)| display);
    let Some((display, encoded)) = row.split_once(TOOL_ID_PREFIX) else { return (row, None); };
    (display, serde_json::from_str::<String>(encoded).ok())
}

fn restored_detail(row: &str) -> Option<(&'static str, String)> {
    let (_, encoded) = row.split_once(RESTORED_TOOL_PREFIX)?;
    let detail: serde_json::Value = serde_json::from_str(encoded).ok()?;
    let label = match detail.get("kind")?.as_str()? {
        "input" => "Input",
        "result" => "Result",
        _ => return None,
    };
    Some((label, detail.get("text")?.as_str()?.to_owned()))
}

fn plain_detail(lines: &mut Vec<Line<'static>>, label: &str, value: &str, width: u16) {
    lines.push(Line::styled(format!("  {label}:"), Style::default().fg(theme::ACCENT)));
    let width = usize::from(width.saturating_sub(2).max(1));
    for source in value.lines() {
        let mut row = String::from("  ");
        let mut used = 0;
        for ch in source.chars() {
            let cells = UnicodeWidthChar::width(ch).unwrap_or(0);
            if used + cells > width && used > 0 {
                lines.push(Line::styled(row, Style::default().fg(theme::SECONDARY)));
                row = String::from("  ");
                used = 0;
            }
            row.push(ch);
            used += cells;
        }
        lines.push(Line::styled(row, Style::default().fg(theme::SECONDARY)));
    }
}

/// One input or result of an open call.
struct CallDetail<'a> {
    call: &'a str,
    expanded: Option<&'a HashSet<FoldKey>>,
    selected: Option<&'a FoldKey>,
    glyphs: bool,
}

impl CallDetail<'_> {
    /// Show the text, or only its size when it is long and nobody opened it.
    fn push(&self, lines: &mut Vec<Line<'static>>, sections: &mut Vec<Section>, label: &'static str, value: &str, width: u16) {
        let mut detail = Vec::new();
        plain_detail(&mut detail, label, value, width);
        let rows = detail.len() - 1;
        if rows <= LONG_DETAIL_ROWS { lines.append(&mut detail); return; }
        let key = FoldKey::Detail(self.call.to_owned(), label);
        let open = self.expanded.is_some_and(|set| set.contains(&key));
        let marker = if self.glyphs { if open { "▾" } else { "▸" } } else if open { "v" } else { ">" };
        // The text's own lines, unless it is one long line wrapped to many.
        let count = match value.lines().count() { 1 => format!("{} characters", value.chars().count()), count => format!("{count} lines") };
        let style = if self.selected == Some(&key) {
            Style::default().fg(theme::ACCENT).add_modifier(Modifier::BOLD)
        } else { Style::default().fg(theme::ACCENT) };
        sections.push(Section { index: key, line: lines.len(), height: 1 });
        lines.push(Line::styled(clip_header(&format!("  {marker} {label} · {count} · Enter"), width), style));
        if open { lines.extend(detail.into_iter().skip(1)); }
    }
}

fn clip_header(text: &str, width: u16) -> String {
    let mut cells = 0;
    text.chars().take_while(|ch| {
        cells += ch.width().unwrap_or(0);
        cells <= usize::from(width)
    }).collect()
}

fn clip_line(spans: Vec<Span<'static>>, width: u16) -> Line<'static> {
    let mut left = usize::from(width);
    Line::from(spans.into_iter().map(|span| {
        let text = clip_header(&span.content, left as u16);
        left -= text.width();
        Span::styled(text, span.style)
    }).filter(|span| !span.content.is_empty()).collect::<Vec<_>>())
}

fn append_markdown(lines: &mut Vec<Line<'static>>, links: &mut Vec<markdown::LinkRegion>,
                   mut rendered: markdown::RenderedMarkdown) {
    for link in &mut rendered.links { link.row += lines.len(); }
    links.extend(rendered.links);
    lines.extend(rendered.lines);
}

fn render_turn(blocks: &mut Vec<Block<'_>>, lines: &mut Vec<Line<'static>>,
               sections: &mut Vec<Section>, links: &mut Vec<markdown::LinkRegion>,
               images: &mut Vec<ImagePlacement>, mermaids: &mut Vec<MermaidPlacement>,
               ready_mermaids: Option<&HashSet<String>>, image_rows: u16, width: u16,
               expanded: Option<&HashSet<FoldKey>>, selected: Option<FoldKey>, cards: &[ToolCard], section_offset: usize, glyphs: bool) {
    let mut prose = String::new();
    let mut speaker = None;
    let flush_prose = |prose: &mut String, lines: &mut Vec<Line<'static>>, links: &mut Vec<markdown::LinkRegion>, speaker| {
        if !prose.is_empty() {
            append_markdown(lines, links, transcript_roles::render_with_links(prose, width, speaker));
            prose.clear();
        }
    };
    // Keep fold identities in transcript order while laying each turn's tool
    // activity out after its final response. New prose must not move the tool
    // section back above the response or change which section is expanded.
    let mut next_index = section_offset + sections.iter().filter(|s| matches!(s.index, FoldKey::Section(_))).count();
    let mut ordered = Vec::with_capacity(blocks.len());
    let mut tools = Vec::new();
    for block in blocks.drain(..) {
        let index = if matches!(block, Block::Tools(_) | Block::Reasoning { .. } | Block::Shell(_))
            || matches!(&block, Block::Message(message) if message.sender.is_some()) {
            let index = next_index;
            next_index += 1;
            Some(index)
        } else { None };
        if matches!(block, Block::Tools(_)) {
            ordered.push((Block::Heading("**Assistant:**"), None));
            tools.push((block, index));
        } else {
            ordered.push((block, index));
        }
    }
    ordered.extend(tools);
    for (block, section_index) in ordered {
        match block {
            Block::Heading(paragraph) => {
                flush_prose(&mut prose, lines, links, speaker);
                if !lines.is_empty() && !lines.last().is_some_and(|line| line.spans.is_empty()) {
                    lines.push(Line::default());
                }
                let next_speaker = transcript_roles::heading(paragraph)
                    .expect("heading blocks contain a recognized role");
                speaker = Some(next_speaker);
            }
            Block::Prose(paragraph) => {
                if !prose.is_empty() { prose.push_str("\n\n"); }
                prose.push_str(paragraph);
            }
            Block::Message(message) => {
                flush_prose(&mut prose, lines, links, speaker);
                if !lines.is_empty() && !lines.last().is_some_and(|line| line.spans.is_empty()) {
                    lines.push(Line::default());
                }
                let peer = message.sender.is_some();
                let fold = section_index.map(FoldKey::Section);
                let open = fold.as_ref().is_none_or(|key| expanded.is_some_and(|set| set.contains(key)));
                let label = if peer {
                    format!("{} {} · Enter {}", if glyphs { if open { "▾" } else { "▸" } } else if open { "v" } else { ">" },
                        message.label_with_style(glyphs), if open { "collapse" } else { "expand" })
                } else { message.label_with_style(glyphs) };
                let header = super::transcript_events::event_field_with_limit(&label, super::MAX_INPUT_BYTES * 2);
                let mut rendered = transcript_roles::render_with_links(&header, width, peer.then_some(Speaker::Peer));
                if let Some(index) = fold {
                    sections.push(Section { index: index.clone(), line: lines.len(), height: rendered.lines.len().max(1) });
                    let style = Style::default().fg(theme::PEER).add_modifier(
                        if selected.as_ref() == Some(&index) { Modifier::BOLD } else { Modifier::empty() });
                    for line in &mut rendered.lines {
                        line.style = line.style.patch(style);
                        for span in &mut line.spans { span.style = span.style.patch(style); }
                    }
                } else {
                    for line in &mut rendered.lines { line.style = line.style.patch(Style::default().fg(theme::MUTED)); }
                }
                append_markdown(lines, links, rendered);
                if open && !message.text.is_empty() {
                    append_markdown(lines, links, transcript_roles::render_with_links(&message.text, width,
                        Some(if peer { Speaker::Peer } else { Speaker::User })));
                } else if open && message.sent {
                    append_markdown(lines, links, transcript_roles::render_with_links("Message body not recorded", width, Some(Speaker::Peer)));
                }
                lines.push(Line::default());
            }
            Block::Image { source, alt } => {
                flush_prose(&mut prose, lines, links, speaker);
                let label = format!(" Image: {alt}");
                let label = label.chars().take(usize::from(width)).collect::<String>();
                lines.push(Line::styled(label, Style::default().fg(theme::SECONDARY)));
                if image_rows > 0 {
                    images.push(ImagePlacement { row: lines.len(), source, alt });
                    lines.extend((0..image_rows).map(|_| Line::default()));
                }
            }
            Block::Mermaid { raw, key } => {
                if image_rows > 0 && ready_mermaids.is_some_and(|ready| ready.contains(&key)) {
                    flush_prose(&mut prose, lines, links, speaker);
                    lines.push(Line::styled(" Mermaid overview", Style::default().fg(theme::SECONDARY)));
                    mermaids.push(MermaidPlacement { row: lines.len(), key });
                    lines.extend((0..image_rows).map(|_| Line::default()));
                }
                // Four halfblock rows contain only eight vertical samples.
                // Keep labels/edges readable and copyable even after a render
                // succeeds; the preview supplements the source fence.
                if !prose.is_empty() { prose.push_str("\n\n"); }
                prose.push_str(&raw);
            }
            Block::Tools(tools) => {
                flush_prose(&mut prose, lines, links, speaker);
                speaker = Some(Speaker::Assistant);
                let index = section_index.expect("foldable blocks have an identity");
                let index = FoldKey::Section(index);
                sections.push(Section { index: index.clone(), line: lines.len(), height: 1 });
                let started = tools.iter().filter(|row| tool_state(row).1 == Outcome::Running).count();
                let count = if started == 0 { tools.len() } else { started };
                let open = expanded.is_some_and(|set| set.contains(&index));
                let marker = if glyphs { if open { "▾" } else { "▸" } } else if open { "v" } else { ">" };
                let summary = format!(" {marker} {}{count} tool call{} · {}",
                    if glyphs { "🛠 " } else { "" }, if count == 1 { "" } else { "s" }, display_tool_name(tool_name(tools[0])));
                let calls: Vec<_> = group_calls(tools, &index).into_iter().map(|(id, rows)| {
                    let card = cards.iter().find(|card| card.id == id);
                    let outcome = call_outcome(card, &rows);
                    (id, rows, card, outcome)
                }).collect();
                let total = |wanted| calls.iter().filter(|(_, _, _, outcome)| *outcome == wanted).count();
                let (failed, running) = (total(Outcome::Failed), total(Outcome::Running));
                // Mixed and unfinished groups stay neutral; the red count says what failed.
                let group = if failed == calls.len() { Outcome::Failed }
                    else if failed == 0 && running == 0 { Outcome::Succeeded } else { Outcome::Running };
                let chosen = selected.as_ref() == Some(&index);
                let failures = if failed == 0 { String::new() } else { format!(" · {failed} failed") };
                // A long tool name gives way before the failures do.
                let room = width.saturating_sub((failures.width() + " · Enter".width()) as u16).max(1);
                let mut header = vec![Span::styled(clip_header(&summary, room), outcome_style(group, chosen))];
                if failed > 0 { header.push(Span::styled(failures, outcome_style(Outcome::Failed, chosen))); }
                header.push(Span::styled(" · Enter", outcome_style(group, chosen)));
                lines.push(clip_line(header, width));
                if open {
                    for (id, rows, card, outcome) in calls {
                        let key = FoldKey::Tool(id.clone());
                        let call_open = expanded.is_some_and(|set| set.contains(&key));
                        sections.push(Section { index: key.clone(), line: lines.len(), height: 1 });
                        let name = card.map_or_else(|| tool_name(rows[0]), |card| card.name.as_str());
                        let status = card.filter(|card| card.outcome() == outcome)
                            .map_or_else(|| outcome.label().to_owned(), ToolCard::status);
                        let style = outcome_style(outcome, selected.as_ref() == Some(&key));
                        let label = format!("  {} {}{} · {status} · Enter",
                            if glyphs { if call_open { "▾" } else { "▸" } } else if call_open { "v" } else { ">" },
                            if glyphs { "🛠 " } else { "" }, display_tool_name(name));
                        lines.push(Line::styled(clip_header(&label, width), style));
                        if !call_open { continue; }
                        let detail = CallDetail { call: &id, expanded, selected: selected.as_ref(), glyphs };
                        if let Some(card) = card {
                            if let Some(input) = &card.input { detail.push(lines, sections, "Input", input, width); }
                            if let Some(result) = &card.result { detail.push(lines, sections, "Result", result, width); }
                        } else {
                            for row in rows {
                                if let Some((label, text)) = restored_detail(row) {
                                    detail.push(lines, sections, label, &text, width);
                                } else {
                                    let (display, _) = tool_identity(row);
                                    append_markdown(lines, links, markdown::render_with_links(display, width));
                                }
                            }
                        }
                    }
                }
            }
            Block::Error(text) => {
                flush_prose(&mut prose, lines, links, speaker);
                lines.push(Line::styled(" ! Error", Style::default().fg(theme::ERROR).add_modifier(Modifier::BOLD)));
                for mut line in markdown::render(&text, width.saturating_sub(2).max(1)) {
                    line.spans.insert(0, ratatui::text::Span::raw("│ "));
                    for span in &mut line.spans { span.style = Style::default().fg(theme::ERROR); }
                    lines.push(line);
                }
                lines.push(Line::default());
            }
            Block::Shell(result) => {
                flush_prose(&mut prose, lines, links, speaker);
                let index = section_index.expect("shell blocks have an identity");
                let index = FoldKey::Section(index);
                sections.push(Section { index: index.clone(), line: lines.len(), height: 1 });
                let open = expanded.is_some_and(|set| set.contains(&index));
                let marker = if glyphs { if open { "▾" } else { "▸" } } else if open { "v" } else { ">" };
                let style = if selected.as_ref() == Some(&index) { Style::default().fg(theme::ACCENT).add_modifier(Modifier::BOLD) } else { Style::default().fg(theme::SECONDARY) };
                let command = markdown::sanitize(&result.command).replace('\n', " ");
                let label = format!(" {marker} !{command} · {}", result.status);
                let label = clip_header(&label, width.saturating_sub(1));
                lines.push(Line::styled(label, style));
                if open { plain_detail(lines, "Local output", &result.output, width); }
                if result.dropped_bytes > 0 { lines.push(Line::styled(format!("  {} output bytes omitted", result.dropped_bytes), Style::default().fg(theme::SECONDARY))); }
            }
            Block::Reasoning { text, tokens, streaming, exact } => {
                flush_prose(&mut prose, lines, links, speaker);
                speaker = Some(Speaker::Assistant);
                let index = section_index.expect("foldable blocks have an identity");
                let index = FoldKey::Section(index);
                sections.push(Section { index: index.clone(), line: lines.len(), height: 1 });
                let open = expanded.is_some_and(|set| set.contains(&index));
                let marker = if glyphs { if open { "▾" } else { "▸" } } else if open { "v" } else { ">" };
                let estimate = if exact { "" } else { "~" };
                let label = format!(" {marker} {}Reasoning/Thinking · {estimate}{tokens} tokens{}",
                    if glyphs { "🧠 " } else { "" }, if streaming { " · receiving" } else { "" });
                let style = if selected.as_ref() == Some(&index) {
                    Style::default().fg(theme::ACCENT).add_modifier(Modifier::BOLD)
                } else { Style::default().fg(theme::SECONDARY) };
                lines.push(Line::styled(clip_header(&label, width), style));
                if open {
                    if text.is_empty() {
                        lines.push(Line::styled(if streaming {
                            "  Waiting for scrubbed content"
                        } else {
                            "  Reasoning content unavailable"
                        }, Style::default().fg(theme::SECONDARY)));
                    } else {
                        append_markdown(lines, links, markdown::render_with_links(&text, width));
                    }
                }
            }
        }
    }
    flush_prose(&mut prose, lines, links, speaker);
}

pub(super) fn render(
    source: &str,
    width: u16,
    expanded: Option<&HashSet<FoldKey>>,
    selected: Option<FoldKey>,
) -> (Vec<Line<'static>>, Vec<Section>) {
    render_with_cards(source, width, expanded, selected, &[])
}

pub(super) fn render_with_cards(
    source: &str,
    width: u16,
    expanded: Option<&HashSet<FoldKey>>,
    selected: Option<FoldKey>,
    cards: &[ToolCard],
) -> (Vec<Line<'static>>, Vec<Section>) {
    let (lines, sections, _) = render_with_links(source, width, expanded, selected.clone(), cards);
    (lines, sections)
}

pub(super) fn render_with_links(
    source: &str, width: u16, expanded: Option<&HashSet<FoldKey>>,
    selected: Option<FoldKey>, cards: &[ToolCard],
) -> (Vec<Line<'static>>, Vec<Section>, Vec<markdown::LinkRegion>) {
    render_with_links_from(source, width, expanded, selected, cards, 0)
}

pub(super) fn render_with_images(
    source: &str, width: u16, expanded: Option<&HashSet<FoldKey>>,
    selected: Option<FoldKey>, cards: &[ToolCard], image_rows: u16, section_offset: usize,
) -> (Vec<Line<'static>>, Vec<Section>, Vec<markdown::LinkRegion>, Vec<ImagePlacement>) {
    let (lines, sections, links, images, _) = render_with_media(
        source, width, expanded, selected, cards, image_rows, section_offset, None);
    (lines, sections, links, images)
}

pub(super) fn render_with_media(
    source: &str, width: u16, expanded: Option<&HashSet<FoldKey>>,
    selected: Option<FoldKey>, cards: &[ToolCard], image_rows: u16, section_offset: usize,
    ready_mermaids: Option<&HashSet<String>>,
) -> (Vec<Line<'static>>, Vec<Section>, Vec<markdown::LinkRegion>, Vec<ImagePlacement>, Vec<MermaidPlacement>) {
    render_with_media_style(source, width, expanded, selected, cards, image_rows, section_offset, ready_mermaids, true)
}

pub(super) fn render_with_media_style(
    source: &str, width: u16, expanded: Option<&HashSet<FoldKey>>,
    selected: Option<FoldKey>, cards: &[ToolCard], image_rows: u16, section_offset: usize,
    ready_mermaids: Option<&HashSet<String>>, glyphs: bool,
) -> (Vec<Line<'static>>, Vec<Section>, Vec<markdown::LinkRegion>, Vec<ImagePlacement>, Vec<MermaidPlacement>) {
    let mut lines = Vec::new();
    let mut sections = Vec::new();
    let mut links = Vec::new();
    let mut images = Vec::new();
    let mut mermaids = Vec::new();
    let mut blocks = Vec::new();
    let preview_limit = if image_rows == 0 { 0 } else {
        MAX_IMAGE_PLACEMENTS.min(MAX_IMAGE_RESERVED_ROWS / usize::from(image_rows))
    };
    let mut preview_count = 0;
    let mut tool_index: Option<usize> = None;
    let mut fence: Option<(u8, usize)> = None;
    let paragraphs: Vec<_> = source.split("\n\n").collect();
    let mut index = 0;
    while index < paragraphs.len() {
        let paragraph = paragraphs[index].trim_matches('\n');
        if fence.is_none() {
            if let Some((end, raw, body)) = standalone_mermaid(&paragraphs, index) {
                blocks.push(Block::Mermaid { raw, key: mermaid_key(&body) });
                index = end + 1;
                continue;
            }
        }
        index += 1;
        if paragraph.is_empty() { continue; }
        if fence.is_none() && matches!(paragraph, "**You:**" | "**Assistant:**") {
            if paragraph == "**You:**" {
                render_turn(&mut blocks, &mut lines, &mut sections, &mut links, &mut images, &mut mermaids,
                    ready_mermaids, image_rows, width, expanded, selected.clone(), cards, section_offset, glyphs);
                tool_index = None;
            }
            blocks.push(Block::Heading(paragraph));
        } else if fence.is_none() && paragraph.starts_with(SHELL_PREFIX) {
            render_turn(&mut blocks, &mut lines, &mut sections, &mut links, &mut images, &mut mermaids,
                ready_mermaids, image_rows, width, expanded, selected.clone(), cards, section_offset, glyphs);
            tool_index = None;
            if let Ok(result) = serde_json::from_str(paragraph.strip_prefix(SHELL_PREFIX).unwrap()) { blocks.push(Block::Shell(result)); }
            else { blocks.push(Block::Prose("Local shell output unavailable")); }
        } else if fence.is_none() && paragraph.starts_with(ERROR_PREFIX) {
            if let Ok(text) = serde_json::from_str::<String>(paragraph.strip_prefix(ERROR_PREFIX).unwrap()) {
                blocks.push(Block::Error(text));
            } else { blocks.push(Block::Error("Error details unavailable".into())); }
        } else if fence.is_none() && paragraph.starts_with(REASONING_PREFIX) {
            blocks.push(reasoning_block(paragraph).unwrap_or(Block::Prose("Reasoning unavailable")));
        } else if fence.is_none() && paragraph.starts_with(super::transcript_messages::PREFIX) {
            if let Some(message) = super::transcript_messages::Message::parse(paragraph) {
                if message.starts_turn {
                    render_turn(&mut blocks, &mut lines, &mut sections, &mut links, &mut images, &mut mermaids,
                        ready_mermaids, image_rows, width, expanded, selected.clone(), cards, section_offset, glyphs);
                    tool_index = None;
                }
                blocks.push(Block::Message(message));
            } else { blocks.push(Block::Prose("Message unavailable")); }
        } else if fence.is_none() && is_tool_row(paragraph) {
            if let Some(index) = tool_index {
                let Block::Tools(tools) = &mut blocks[index] else { unreachable!() };
                tools.push(paragraph);
            } else {
                tool_index = Some(blocks.len());
                blocks.push(Block::Tools(vec![paragraph]));
            }
        } else {
            if fence.is_none() && preview_count < preview_limit
                && !paragraph.lines().any(|line| fence_marker(line).is_some()) {
                let mut from = 0;
                let inline = inline_local_images(paragraph, preview_limit - preview_count);
                if !inline.is_empty() {
                    for image in inline {
                        if from < image.range.start {
                            blocks.push(Block::Prose(&paragraph[from..image.range.start]));
                        }
                        blocks.push(Block::Image { source: image.source, alt: image.alt });
                        preview_count += 1;
                        from = image.range.end;
                    }
                    if from < paragraph.len() {
                        blocks.push(Block::Prose(&paragraph[from..]));
                    }
                    continue;
                }
            }
            blocks.push(Block::Prose(paragraph));
            for line in paragraph.lines() {
                if let Some((kind, count, tail)) = fence_marker(line) {
                    match fence {
                        Some((open, minimum)) if open == kind && count >= minimum && tail.trim().is_empty() => fence = None,
                        None => fence = Some((kind, count)),
                        _ => {}
                    }
                }
            }
        }
    }
    render_turn(&mut blocks, &mut lines, &mut sections, &mut links, &mut images, &mut mermaids,
        ready_mermaids, image_rows, width, expanded, selected.clone(), cards, section_offset, glyphs);
    (lines, sections, links, images, mermaids)
}

pub(super) fn render_with_links_from(
    source: &str, width: u16, expanded: Option<&HashSet<FoldKey>>,
    selected: Option<FoldKey>, cards: &[ToolCard], section_offset: usize,
) -> (Vec<Line<'static>>, Vec<Section>, Vec<markdown::LinkRegion>) {
    let (lines, sections, links, _) =
        render_with_images(source, width, expanded, selected, cards, 0, section_offset);
    (lines, sections, links)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tool_cards::ToolCards;
    use serde_json::json;

    #[test]
    fn mermaid_png_keys_bind_source_renderer_and_width() {
        let source = mermaid_key("graph TD\nA-->B");
        let key = mermaid_cache_key(&source, "renderer-a", 40);
        assert_eq!(key.len(), 64);
        assert_ne!(key, mermaid_cache_key(&mermaid_key("graph TD\nA-->C"), "renderer-a", 40));
        assert_ne!(key, mermaid_cache_key(&source, "renderer-b", 40));
        assert_ne!(key, mermaid_cache_key(&source, "renderer-a", 80));
    }

    #[test]
    fn mermaid_fence_stays_markdown_without_a_ready_local_render() {
        let source = "**Assistant:**\n\nBefore [link](https://example.com).\n\n```mermaid\ngraph TD\nA-->B\n```\n\nAfter.";
        let (baseline, sections, links, images) = render_with_images(
            source, 40, None, None, &[], IMAGE_ROWS, 0);
        let (fallback, fallback_sections, fallback_links, fallback_images, diagrams) =
            render_with_media(source, 40, None, None, &[], IMAGE_ROWS, 0, Some(&HashSet::new()));
        assert_eq!(fallback, baseline);
        assert_eq!(fallback_sections, sections);
        assert_eq!(fallback_links, links);
        assert_eq!(fallback_images, images);
        assert!(diagrams.is_empty());
        assert!(baseline.iter().any(|line| line.to_string().contains("graph TD")));
    }

    #[test]
    fn ready_mermaid_uses_bounded_rows_and_moves_link_geometry() {
        let source = "**Assistant:**\n\n```mermaid\ngraph TD\n\nA-->B\n```\n\nSee [details](https://example.com).";
        let diagrams = mermaid_sources(source);
        assert_eq!(diagrams, vec!["graph TD\n\nA-->B"]);
        let key = mermaid_key(&diagrams[0]);
        let ready = HashSet::from([key.clone()]);
        let (lines, _, links, _, placements) =
            render_with_media(source, 40, None, None, &[], IMAGE_ROWS, 0, Some(&ready));
        assert_eq!(placements, vec![MermaidPlacement { row: 1, key }]);
        assert!(lines[1..=4].iter().all(|line| line.spans.is_empty()));
        assert!(lines.iter().skip(5).any(|line| line.to_string().contains("graph TD")));
        assert!(lines.iter().skip(5).any(|line| line.to_string().contains("A-->B")));
        assert_eq!(lines[links[0].row].to_string().trim(), "See details.");
        assert_eq!(links[0].url.as_ref(), "https://example.com");
        let (text, _, _, _, placements) =
            render_with_media(source, 40, None, None, &[], 0, 0, Some(&ready));
        assert!(placements.is_empty());
        assert!(text.iter().any(|line| line.to_string().contains("graph TD")));
    }

    #[test]
    fn mermaid_inside_outer_fence_and_incomplete_fence_are_not_scheduled() {
        let nested = "````md\n```mermaid\ngraph TD\nA-->B\n```\n````";
        assert!(mermaid_sources(nested).is_empty());
        assert!(mermaid_sources("```mermaid\ngraph TD\nA-->B").is_empty());
        assert!(mermaid_sources("Prefix\n```mermaid\ngraph TD\nA-->B\n```").is_empty());
        assert!(mermaid_sources("```mermaid\nA-->B\n```\ntrailing text").is_empty());
    }

    #[test]
    fn mermaid_fence_scan_work_is_linear_for_many_paragraphs_and_incomplete_input() {
        let body = vec!["A"; 5_100].join("\n\n");
        let mut source = String::new();
        for index in 0..31 {
            source.push_str("```mermaid\ngraph TD\n");
            source.push_str(&body);
            source.push_str("\n```");
            if index < 30 { source.push_str("\n\n"); }
        }
        assert!(source.len() <= 512 * 1024);
        let (diagrams, scanned) = mermaid_sources_with_work(&source);
        assert_eq!(diagrams.len(), 31);
        assert!(scanned <= source.len() * 4, "scanned {scanned} bytes for {} input bytes", source.len());

        let incomplete = format!("```mermaid\ngraph TD\n{body}");
        let (diagrams, scanned) = mermaid_sources_with_work(&incomplete);
        assert!(diagrams.is_empty());
        assert!(scanned <= incomplete.len() * 4,
            "scanned {scanned} bytes for {} incomplete input bytes", incomplete.len());
    }

    #[test]
    fn local_attachment_reserves_rows_without_moving_link_targets() {
        let source = "**You:**\n\n![chart](/home/user/chart.png)\n\n**Assistant:**\n\nSee [details](https://example.com).";
        let (lines, _, links, images) =
            render_with_images(source, 34, None, None, &[], IMAGE_ROWS, 0);
        assert_eq!(images, vec![ImagePlacement {
            row: 1, source: "/home/user/chart.png".into(), alt: "chart".into(),
        }]);
        assert!(lines[0].to_string().contains("Image: chart"));
        assert!(lines[1..=4].iter().all(|line| line.spans.is_empty()));
        assert_eq!(links.len(), 1);
        assert_eq!(lines[links[0].row].to_string().trim(), "See details.");
        assert_eq!(links[0].url.as_ref(), "https://example.com");
        let (text_lines, _, _, text_images) =
            render_with_images(source, 34, None, None, &[], 0, 0);
        assert!(text_images.is_empty());
        assert_eq!(text_lines.len() + usize::from(IMAGE_ROWS) - 1, lines.len());
    }

    #[test]
    fn inline_local_images_preserve_order_alt_and_clickable_link_rows() {
        let source = "**Assistant:**\n\nRead [the guide](https://one.example) before ![graph](/home/user/graph.png) and [the result](https://two.example) after ![status](/home/user/status.png).\n\nEnd.";
        let (lines, _, links, images) =
            render_with_images(source, 48, None, None, &[], IMAGE_ROWS, 0);
        assert_eq!(images.iter().map(|image| (image.source.as_str(), image.alt.as_str()))
            .collect::<Vec<_>>(), [
                ("/home/user/graph.png", "graph"),
                ("/home/user/status.png", "status"),
            ]);
        assert!(images[0].row < images[1].row);
        assert!(lines[images[0].row - 1].to_string().contains("Image: graph"));
        assert!(lines[images[1].row - 1].to_string().contains("Image: status"));
        for image in &images {
            assert!(lines[image.row..image.row + usize::from(IMAGE_ROWS)]
                .iter().all(|line| line.spans.is_empty()));
        }
        assert_eq!(links.iter().map(|link| link.url.as_ref()).collect::<Vec<_>>(),
            ["https://one.example", "https://two.example"]);
        assert!(lines[links[0].row].to_string().contains("the guide"));
        assert!(lines[links[1].row].to_string().contains("the result"));
        assert!(links[0].row < images[0].row && images[0].row < links[1].row
            && links[1].row < images[1].row);
        assert!(shown(&lines).contains("End."));
        let (text, _, text_links, no_images) =
            render_with_images(source, 48, None, None, &[], 0, 0);
        assert!(no_images.is_empty());
        let text_display = shown(&text).split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(text_display.contains("before graph and the result after status."), "{text_display}");
        assert_eq!(text_links.len(), 4);
    }

    #[test]
    fn nested_and_remote_images_remain_text_only() {
        let source = "**Assistant:**\n\n[![linked](/home/user/linked.png)](https://example.com) and ![remote](https://example.com/a.png).\n\n- ![listed](/home/user/list.png)\n\n> ![quoted](/home/user/quote.png)\n\n**![bold](/home/user/bold.png)**\n\n`![code](/home/user/code.png)`\n\n```md\n![fenced](/home/user/fenced.png)\n```";
        let (lines, _, links, images) =
            render_with_images(source, 60, None, None, &[], IMAGE_ROWS, 0);
        assert!(images.is_empty());
        let display = shown(&lines);
        for alt in ["linked", "remote", "listed", "quoted", "bold", "code", "fenced"] {
            assert!(display.contains(alt), "missing {alt}");
        }
        assert!(links.iter().any(|link| link.url.as_ref() == "https://example.com"));
    }

    #[test]
    fn image_followed_by_outer_fence_does_not_preview_fenced_source() {
        let source = "**Assistant:**\n\nBefore ![local](/home/user/local.png)\n```md\n![fenced](/home/user/fenced.png)\n\n![still fenced](/home/user/other.png)\n```\n\nAfter ![shown](/home/user/shown.png)";
        let (_, _, _, images) =
            render_with_images(source, 48, None, None, &[], IMAGE_ROWS, 0);
        assert_eq!(images.iter().map(|image| image.alt.as_str()).collect::<Vec<_>>(),
            ["shown"]);
    }

    #[test]
    fn image_placement_and_row_budget_falls_back_to_markdown_across_turns() {
        let first = (0..20).map(|index| format!("![first-{index}](/image/{index}.png)"))
            .collect::<Vec<_>>().join(" ");
        let second = (0..180).map(|index| format!("![second-{index}](/more/{index}.png)"))
            .collect::<Vec<_>>().join(" ");
        let source = format!("**Assistant:**\n\n{first}\n\n**You:**\n\n{second} [tail](https://example.com/end)");
        let (lines, _, links, images) =
            render_with_images(&source, 80, None, None, &[], IMAGE_ROWS, 0);
        assert_eq!(images.len(), MAX_IMAGE_PLACEMENTS);
        assert_eq!(images.iter().filter(|image| image.alt.starts_with("first-")).count(), 20);
        assert_eq!(images.iter().filter(|image| image.alt.starts_with("second-")).count(), 12);
        assert_eq!(images.len() * usize::from(IMAGE_ROWS), MAX_IMAGE_RESERVED_ROWS);
        assert!(images.iter().all(|image| lines[image.row..image.row + usize::from(IMAGE_ROWS)]
            .iter().all(|line| line.spans.is_empty())));
        assert!(lines.len() < 350, "{} rows from bounded transcript", lines.len());
        let display = shown(&lines);
        assert!(display.contains("second-179"), "last image must retain alt-text fallback");
        let tail = links.iter().find(|link| link.url.as_ref() == "https://example.com/end")
            .expect("ordinary link after fallback stays clickable");
        assert!(lines[tail.row].to_string().contains("tail"));

        let (_, _, _, tall_images) =
            render_with_images(&source, 80, None, None, &[], 16, 0);
        assert_eq!(tall_images.len(), MAX_IMAGE_RESERVED_ROWS / 16);
    }

    #[test]
    fn protocol_relative_url_remains_text_only_beside_local_preview() {
        let source = "**Assistant:**\n\n![cdn](//example.com/a.png) then ![local](/home/user/local.png)";
        let (lines, _, _, images) =
            render_with_images(source, 60, None, None, &[], IMAGE_ROWS, 0);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].alt, "local");
        assert!(shown(&lines).contains("cdn"));
    }

    #[test]
    fn fenced_and_remote_images_keep_the_plain_markdown_path() {
        let source = "```md\n![example](/home/user/example.png)\n```\n\n![remote](https://example.com/a.png)";
        let (lines, _, _, images) =
            render_with_images(source, 40, None, None, &[], IMAGE_ROWS, 0);
        assert!(images.is_empty());
        let displayed = shown(&lines);
        assert!(displayed.contains("![example]"));
        assert!(displayed.contains("remote"));
    }

    fn shown(lines: &[Line<'_>]) -> String {
        lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")
    }

    fn opened(source: &str) -> HashSet<FoldKey> {
        let mut keys = HashSet::from([FoldKey::Section(0)]);
        let (_, sections) = render(source, 80, Some(&keys), None);
        keys.extend(sections.into_iter().map(|section| section.index).filter(|key| matches!(key, FoldKey::Tool(_))));
        keys
    }

    #[test]
    fn repeated_legacy_names_remain_separate_calls() {
        let source = "Tool: Read started · first\n\nTool: Read finished · one\n\nTool: Read started · second\n\nTool: Read finished · two";
        let keys = HashSet::from([FoldKey::Section(0), FoldKey::Tool("legacy:Section(0):0".into())]);
        let (lines, sections) = render(source, 80, Some(&keys), None);
        assert_eq!(sections.len(), 3);
        let text = shown(&lines);
        assert!(text.contains("first") && text.contains("one"));
        assert!(!text.contains("second") && !text.contains(" · two"));
    }

    #[test]
    fn calls_expand_independently_and_follow_ids_across_streams_and_reordering() {
        let mut cards = ToolCards::default();
        for (id, secret) in [("one", "first input"), ("two", "second input")] {
            cards.record("s", "tool_call", &json!({"id":id,"name":"Read","input":secret}));
        }
        let row = |id| format!("Tool: Read started{TOOL_ID_PREFIX}{}", json!(id));
        let source = format!("{}\n\n{}", row("one"), row("two"));
        let keys = HashSet::from([FoldKey::Section(0), FoldKey::Tool("one".into())]);
        let (lines, sections) = render_with_cards(&source, 80, Some(&keys), None, cards.for_session("s"));
        assert_eq!(sections.len(), 3);
        assert!(shown(&lines).contains("first input"));
        assert!(!shown(&lines).contains("second input"));
        cards.record("s", "tool_result_detail", &json!({"id":"one","text":"streamed result"}));
        let reordered = format!("{}\n\n{}", row("two"), row("one"));
        let (lines, _) = render_with_cards(&reordered, 80, Some(&keys), None, cards.for_session("s"));
        assert!(shown(&lines).contains("first input"));
        assert!(shown(&lines).contains("streamed result"));
        assert!(!shown(&lines).contains("second input"));
    }

    #[test]
    fn local_shell_output_has_its_own_fold_and_never_parses_output_as_tools() {
        let result = crate::shell::Result { id: 1, command: "echo output".into(), output: "Tool: Write started\n**Assistant:**\nplain output".into(), status: "exit 0".into(), running: false, dropped_bytes: 7 };
        let source = format!("{SHELL_PREFIX}{}", serde_json::to_string(&result).unwrap());
        let (lines, sections) = render(&source, 80, None, None); assert_eq!(sections.len(), 1);
        assert!(!shown(&lines).contains("plain output")); assert!(shown(&lines).contains("7 output bytes omitted"));
        let (lines, sections) = render(&source, 80, Some(&opened(&source)), None);
        assert_eq!(sections.len(), 1); assert!(shown(&lines).contains("Tool: Write started")); assert!(shown(&lines).contains("plain output"));
    }

    #[test]
    fn one_section_per_turn_even_with_interleaved_answer() {
        let transcript = "**You:**\n\nFirst\n\nTool: Read started · first-input\n\nThinking\n\nTool: Read finished · first-result\n\nTool: Write started · second-input\n\n**You:**\n\nSecond\n\nTool: Search started · third-input";
        let (lines, sections) = render(transcript, 80, None, None);
        assert_eq!(sections.len(), 2);
        assert!(shown(&lines).contains("2 tool calls"));
        assert!(!shown(&lines).contains("first-input"));
        assert!(shown(&lines).contains("Thinking"));
        let (lines, _) = render(transcript, 80, Some(&opened(transcript)), Some(FoldKey::Section(0)));
        let text = shown(&lines);
        assert!(text.contains("first-input") && text.contains("first-result") && text.contains("second-input"));
        assert!(!text.contains("third-input"));
    }

    #[test]
    fn tools_follow_final_response_collapsed_and_expanded() {
        let source = "**You:**\n\nQuestion\n\n**Assistant:**\n\nFirst response\n\nTool: Read started · input\n\nSecond response\n\nTool: Read finished · result\n\nLast response";
        for expanded in [None, Some(HashSet::from([FoldKey::Section(0)]))] {
            let (lines, sections) = render(source, 80, expanded.as_ref(), None);
            let text = shown(&lines);
            assert!(text.find("Last response").unwrap() < text.find("1 tool call").unwrap());
            assert_eq!(sections.len(), if expanded.is_some() { 2 } else { 1 });
            if expanded.is_some() { assert!(text.find("Last response").unwrap() < text.find("Read ·").unwrap()); }
        }
    }

    #[test]
    fn tool_identity_survives_later_reasoning_and_stays_in_its_turn() {
        let reasoning = format!("{REASONING_PREFIX}{}", json!({"text":"hidden thinking", "tokens":10, "streaming":false}));
        let source = format!("**You:**\n\nFirst question\n\nTool: Read started · visible input\n\n{reasoning}\n\n**Assistant:**\n\nFinal answer\n\n**You:**\n\nNext question");
        let (lines, sections) = render(&source, 80, Some(&opened(&source)), None);
        let text = shown(&lines);
        assert!(text.find("Final answer").unwrap() < text.find("1 tool call").unwrap());
        assert!(text.find("1 tool call").unwrap() < text.find("Next question").unwrap());
        assert!(text.contains("visible input"));
        assert!(!text.contains("hidden thinking"));
        assert_eq!(sections.iter().map(|section| section.index.clone()).collect::<Vec<_>>(), vec![FoldKey::Section(1), FoldKey::Section(0), FoldKey::Tool("legacy:Section(0):0".into())]);
    }

    #[test]
    fn reasoning_stays_collapsed_with_a_live_token_count() {
        let marker = format!("{REASONING_PREFIX}{}", serde_json::json!({
            "text":"private reasoning\nwith a second line", "tokens":42, "streaming":true
        }));
        let source = format!("**You:**\n\nQuestion\n\n**Assistant:**\n\n{marker}\n\nAnswer");
        let (lines, sections) = render(&source, 80, None, None);
        assert_eq!(sections.len(), 1);
        assert!(shown(&lines).contains("Reasoning/Thinking · ~42 tokens · receiving"));
        assert!(!shown(&lines).contains("private reasoning"));
        assert!(shown(&lines).contains("Answer"));
        let (expanded, _) = render(&source, 80, Some(&opened(&source)), Some(FoldKey::Section(0)));
        assert!(shown(&expanded).contains("private reasoning"));
        assert!(shown(&expanded).contains("with a second line"));
    }

    #[test]
    fn expanded_tool_section_uses_scrubbed_detail_instead_of_short_summary() {
        let mut cards = ToolCards::default();
        cards.record("s", "tool_call", &json!({"id":"call-1","name":"Read","input":{"path":"a.rs"}}));
        cards.record("s", "tool_result", &json!({"id":"call-1","name":"Read","result_summary":"short"}));
        let detail = "long result ".repeat(80);
        cards.record("s", "tool_result_detail", &json!({"id":"call-1","text":detail}));
        let source = format!("**Assistant:**\n\nTool: Read started{TOOL_ID_PREFIX}\"call-1\"\n\nTool: Read finished · short{TOOL_ID_PREFIX}\"call-1\"");
        let (collapsed, sections) = render_with_cards(&source, 80, None, None, cards.for_session("s"));
        assert_eq!(sections.len(), 1);
        assert!(!shown(&collapsed).contains("long result"));
        let (expanded, _) = render_with_cards(&source, 80, Some(&opened(&source)), None, cards.for_session("s"));
        let visible = shown(&expanded);
        assert!(visible.contains("a.rs"));
        assert!(visible.contains("long result"));
        assert!(!visible.contains(TOOL_ID_PREFIX));
        assert!(!visible.contains("finished · short"));
    }

    /// Every colour on the one row that contains `text`.
    fn colors(lines: &[Line<'_>], text: &str) -> Vec<ratatui::style::Color> {
        let mut rows = lines.iter().filter(|line| line.to_string().contains(text));
        let row = rows.next().unwrap_or_else(|| panic!("no row with {text}"));
        assert!(rows.next().is_none(), "more than one row with {text}");
        row.spans.iter().map(|span| row.style.patch(span.style).fg.unwrap()).collect()
    }

    #[test]
    fn calls_show_their_outcome_in_colour_live_and_restored() {
        // The good call's output names every state a row can have.
        let good = "0 failed, 3 finished, 1 started";
        let mut cards = ToolCards::default();
        for (id, name) in [("a", "Good"), ("b", "Bad"), ("c", "Busy")] {
            cards.record("s", "tool_call", &json!({"id":id,"name":name,"input":"go"}));
        }
        cards.record("s", "tool_result", &json!({"id":"a","name":"Good","result_summary":good,"is_error":false,"duration_ms":5}));
        cards.record("s", "tool_result", &json!({"id":"b","name":"Bad","result_summary":"exit 2","is_error":true}));
        let live = ["Good started|a", "Bad started|b", "Busy started|c"].map(|row| {
            let (row, id) = row.split_once('|').unwrap();
            format!("Tool: {row}{TOOL_ID_PREFIX}\"{id}\"")
        }).join("\n\n");
        let live = format!("**Assistant:**\n\n{live}");
        let use_of = |id: &str, name: &str| json!({"type":"tool_use","id":id,"name":name,"input":{"x":1}});
        let records = [
            json!({"type":"user","message":{"content":"go"}}),
            json!({"type":"assistant","message":{"content":[use_of("a", "Good"), use_of("b", "Bad"), use_of("c", "Busy")]}}),
            json!({"type":"user","message":{"content":[
                {"type":"tool_result","tool_use_id":"a","content":good},
                {"type":"tool_result","tool_use_id":"b","is_error":true,"content":"exit 2"}]}}),
        ];
        let restored = crate::history::render(&crate::transport::TranscriptSnapshot {
            bytes: records.iter().map(serde_json::Value::to_string).collect::<Vec<_>>().join("\n").into_bytes(), ..Default::default() });
        let open = HashSet::from([FoldKey::Section(0)]);
        for (source, cards) in [(live.as_str(), cards.for_session("s")), (restored.as_str(), &[][..])] {
            let (lines, _) = render_with_cards(source, 80, Some(&open), None, cards);
            assert_eq!(colors(&lines, "Good · finished"), [theme::SUCCESS], "{}", shown(&lines));
            assert_eq!(colors(&lines, "Bad · failed"), [theme::ERROR]);
            assert_eq!(colors(&lines, "Busy · running"), [theme::SECONDARY]);
            // Folded, the group still says that something failed.
            let (lines, _) = render_with_cards(source, 80, None, None, cards);
            assert_eq!(colors(&lines, "3 tool calls · Good · 1 failed · Enter"), [theme::SECONDARY, theme::ERROR, theme::SECONDARY]);
            let (lines, _) = render_with_cards(source, 30, None, None, cards);
            assert!(shown(&lines).contains("1 failed"), "a narrow pane keeps the failure: {}", shown(&lines));
            assert!(lines.iter().all(|line| line.width() <= 30));
        }
    }

    #[test]
    fn a_state_word_in_a_name_or_an_output_is_not_the_state() {
        for (row, name, outcome) in [
            ("Tool: mcp__ci__get_failed_jobs finished · ok", "mcp__ci__get_failed_jobs", Outcome::Succeeded),
            ("Tool: List failed jobs started", "List failed jobs", Outcome::Running),
            ("Tool: List failed jobs finished (12ms) · 2 failed", "List failed jobs", Outcome::Succeeded),
            ("Tool: Show finished runs failed · 3 finished", "Show finished runs", Outcome::Failed),
            ("[Tool: Read]", "Read", Outcome::Running),
        ] {
            assert_eq!(tool_state(row), (name, outcome), "{row}");
        }
        let source = "**Assistant:**\n\nTool: List failed jobs started · all\n\nTool: List failed jobs finished · 2 failed";
        let (lines, _) = render_with_cards(source, 80, None, None, &[]);
        assert!(colors(&lines, "1 tool call · List failed jobs").iter().all(|color| *color == theme::SUCCESS), "{}", shown(&lines));
    }

    #[test]
    fn a_group_is_coloured_whole_only_when_every_call_agrees() {
        let group = |outcomes: &[bool], selected: Option<FoldKey>| {
            let mut cards = ToolCards::default();
            let mut source = "**Assistant:**".to_owned();
            for (id, failed) in outcomes.iter().enumerate() {
                cards.record("s", "tool_call", &json!({"id":id.to_string(),"name":"Bash"}));
                cards.record("s", "tool_result", &json!({"id":id.to_string(),"name":"Bash","result_summary":"x","is_error":failed}));
                source.push_str(&format!("\n\nTool: Bash started{TOOL_ID_PREFIX}\"{id}\""));
            }
            render_with_cards(&source, 80, None, selected, cards.for_session("s")).0
        };
        assert!(colors(&group(&[false, false], None), "2 tool calls").iter().all(|color| *color == theme::SUCCESS));
        let failed = group(&[true], None);
        assert!(shown(&failed).contains("1 tool call · Bash · 1 failed · Enter"));
        assert!(colors(&failed, "1 tool call").iter().all(|color| *color == theme::ERROR));
        // Selecting a group keeps its colour and marks it another way.
        let chosen = group(&[true], Some(FoldKey::Section(0)));
        assert!(colors(&chosen, "1 tool call").iter().all(|color| *color == theme::ERROR));
        let row = chosen.iter().find(|line| line.to_string().contains("1 tool call")).unwrap();
        assert!(row.spans.iter().all(|span| span.style.bg == Some(theme::HIGHLIGHT) && span.style.add_modifier.contains(Modifier::BOLD)));
    }

    #[test]
    fn a_long_result_stays_folded_inside_its_open_call() {
        let long = (1..=300).map(|line| format!("row {line}")).collect::<Vec<_>>().join("\n");
        let mut cards = ToolCards::default();
        for (id, result) in [("a", long.as_str()), ("b", "short answer")] {
            cards.record("s", "tool_call", &json!({"id":id,"name":"Bash","input":{"command":format!("run {id}")}}));
            cards.record("s", "tool_result", &json!({"id":id,"name":"Bash","result_summary":result}));
        }
        let live = format!("**Assistant:**\n\nTool: Bash started{TOOL_ID_PREFIX}\"a\"\n\nTool: Bash started{TOOL_ID_PREFIX}\"b\"");
        let records = [
            json!({"type":"user","message":{"content":"go"}}),
            json!({"type":"assistant","message":{"content":[
                {"type":"tool_use","id":"a","name":"Bash","input":{"command":"run a"}},
                {"type":"tool_use","id":"b","name":"Bash","input":{"command":"run b"}}]}}),
            json!({"type":"user","message":{"content":[
                {"type":"tool_result","tool_use_id":"a","content":long},
                {"type":"tool_result","tool_use_id":"b","content":"short answer"}]}}),
        ];
        let restored = crate::history::render(&crate::transport::TranscriptSnapshot {
            bytes: records.iter().map(serde_json::Value::to_string).collect::<Vec<_>>().join("\n").into_bytes(), ..Default::default() });
        let result = FoldKey::Detail("a".into(), "Result");
        for (source, cards) in [(live.as_str(), cards.for_session("s")), (restored.as_str(), &[][..])] {
            let mut open = HashSet::from([FoldKey::Section(0), FoldKey::Tool("a".into()), FoldKey::Tool("b".into())]);
            let (lines, sections) = render_with_cards(source, 80, Some(&open), None, cards);
            let text = shown(&lines);
            assert!(text.contains("run a") && text.contains("short answer"), "{text}");
            assert!(text.contains("Result · 300 lines · Enter") && !text.contains("row 1\n") && !text.contains("row 300"), "{text}");
            let fold = sections.iter().find(|section| section.index == result).expect("a fold to select and click");
            assert!(shown(&lines[fold.line..=fold.line]).contains("300 lines"), "the fold sits on its own row");
            assert_eq!(sections.iter().filter(|section| matches!(section.index, FoldKey::Detail(..))).count(), 1);
            open.insert(result.clone());
            let text = shown(&render_with_cards(source, 80, Some(&open), None, cards).0);
            assert!(text.contains("row 1\n") && text.contains("row 300"), "{text}");
            // Folding the call hides everything in it.
            open.remove(&FoldKey::Tool("a".into()));
            assert!(!shown(&render_with_cards(source, 80, Some(&open), None, cards).0).contains("row 300"));
        }
    }

    #[test]
    fn only_details_past_the_limit_fold() {
        let show = |value: &str, width| {
            let mut cards = ToolCards::default();
            cards.record("s", "tool_call", &json!({"id":"a","name":"Write","input":value}));
            let open = HashSet::from([FoldKey::Section(0), FoldKey::Tool("a".into())]);
            let source = format!("**Assistant:**\n\nTool: Write started{TOOL_ID_PREFIX}\"a\"");
            shown(&render_with_cards(&source, width, Some(&open), None, cards.for_session("s")).0)
        };
        let rows = |count: usize| vec!["x"; count].join("\n");
        assert!(!show(&rows(LONG_DETAIL_ROWS), 80).contains("lines"));
        assert!(show(&rows(LONG_DETAIL_ROWS + 1), 80).contains("Input · 21 lines · Enter"), "a long input folds too");
        // What counts is the space it takes, so one very long line folds as well.
        assert!(show(&"y".repeat(5000), 80).contains("Input · 5000 characters · Enter"));
        assert!(!show(&"y".repeat(200), 80).contains("characters"));
    }

    #[test]
    fn restored_same_name_tools_keep_independent_persisted_ids() {
        let records = [
            json!({"type":"user","message":{"content":"inspect"}}),
            json!({"type":"assistant","message":{"content":[
                {"type":"tool_use","id":"a","name":"Read","input":"first restored"},
                {"type":"tool_use","id":"b","name":"Read","input":"second restored"}]}}),
            json!({"type":"user","message":{"content":[
                {"type":"tool_result","tool_use_id":"a","content":"first result"},
                {"type":"tool_result","tool_use_id":"b","content":"second result"}]}}),
        ];
        let source = crate::history::render(&crate::transport::TranscriptSnapshot {
            bytes: records.iter().map(serde_json::Value::to_string).collect::<Vec<_>>().join("\n").into_bytes(),
            earlier_bytes_omitted: false,
            ..Default::default()
        });
        let keys = HashSet::from([FoldKey::Section(0), FoldKey::Tool("a".into())]);
        let (lines, sections) = render(&source, 80, Some(&keys), None);
        assert_eq!(sections.len(), 3);
        let text = shown(&lines);
        assert!(text.contains("first restored") && text.contains("first result"));
        assert!(!text.contains("second restored") && !text.contains("second result"));
    }

    #[test]
    fn restored_tool_detail_is_hidden_until_expanded_and_keeps_multiline_result() {
        let result = "first line\n".to_owned() + &"second line ".repeat(80);
        let records = format!("{}\n{}\n{}\n",
            serde_json::json!({"type":"user","message":{"content":"question"}}),
            serde_json::json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Read","input":{"path":"src/main.rs"}}]}}),
            serde_json::json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":result}]}}));
        let source = crate::history::render(&crate::transport::TranscriptSnapshot {
            bytes: records.into_bytes(), earlier_bytes_omitted: false, ..Default::default()
        });
        let (collapsed, sections) = render(&source, 80, None, None);
        assert_eq!(sections.len(), 1);
        assert!(shown(&collapsed).contains("1 tool call"));
        assert!(!shown(&collapsed).contains("second line"));
        let (expanded, _) = render(&source, 80, Some(&opened(&source)), None);
        let visible = shown(&expanded);
        assert!(visible.contains("src/main.rs"));
        assert!(visible.contains("first line"));
        assert!(visible.contains("second line"));
        assert!(!visible.contains(RESTORED_TOOL_PREFIX));
    }

    #[test]
    fn restored_codex_events_expand_input_and_full_result() {
        let records = [
            json!({"type":"user","message":{"content":"inspect"}}),
            json!({"type":"tool_call","engine":"codex","data":{"id":"c1","name":"Read","input":{"path":"src/main.rs"}}}),
            json!({"type":"tool_result","engine":"codex","data":{"id":"c1","name":"Read","result_summary":"short"}}),
            json!({"type":"tool_result_detail","engine":"codex","data":{"id":"c1","text":"first line\n"}}),
            json!({"type":"tool_result_detail","engine":"codex","data":{"id":"c1","text":"second line"}}),
        ];
        let source = crate::history::render(&crate::transport::TranscriptSnapshot {
            bytes: records.iter().map(serde_json::Value::to_string).collect::<Vec<_>>().join("\n").into_bytes(),
            earlier_bytes_omitted: false,
            ..Default::default()
        });
        let (collapsed, sections) = render(&source, 80, None, None);
        assert_eq!(sections.len(), 1);
        assert!(!shown(&collapsed).contains("second line"));
        let (expanded, _) = render(&source, 80, Some(&opened(&source)), None);
        let visible = shown(&expanded);
        assert!(visible.contains("src/main.rs"));
        assert!(visible.contains("first line"));
        assert!(visible.contains("second line"));
        assert!(!visible.contains("finished · short"));
    }

    #[test]
    fn speakers_stay_distinct_around_a_collapsed_tool_section() {
        let source = "**You:**\n\nCheck **this**.\n\n**Assistant:**\n\nWorking.\n\nTool: Read started · hidden-path\n\nDone.";
        let (lines, sections) = render(source, 40, None, None);
        assert_eq!(sections.len(), 1);
        assert!(lines[0].to_string().starts_with("│ Check this."));
        assert!(lines.iter().any(|line| line.to_string().starts_with("│ Check this.")
            && line.style.bg == Some(theme::HIGHLIGHT)));
        assert!(!shown(&lines).contains("● Assistant"));
        assert!(!shown(&lines).contains("❯ You"));
        assert!(shown(&lines).contains("1 tool call"));
        assert!(!shown(&lines).contains("hidden-path"));
        assert!(shown(&lines).contains("Done."));
    }

    #[test]
    fn restored_tool_labels_fold_and_expand() {
        let source = "**You:**\n\nQuestion\n\n[Tool: Search]\n\n[Tool: Read]\n\n**Assistant:**\n\nAnswer";
        let (lines, sections) = render(source, 80, None, None);
        assert_eq!(sections.len(), 1);
        assert!(shown(&lines).contains("2 tool calls"));
        assert!(!shown(&lines).contains("[Tool: Search]"));
        let (lines, _) = render(source, 80, Some(&opened(&source)), None);
        assert!(shown(&lines).contains("Search · running"));
    }

    #[test]
    fn code_fence_tool_text_is_not_folded() {
        let (lines, sections) = render("```\n\nTool: Read started\n\n```", 80, None, None);
        assert!(sections.is_empty());
        assert!(shown(&lines).contains("Tool: Read started"));
    }

    #[test]
    fn code_fence_role_label_is_not_a_message_heading() {
        let (lines, sections) = render("**Assistant:**\n\n```text\n\n**You:**\n\n```\n\nDone.", 80, None, None);
        assert!(sections.is_empty());
        assert!(!shown(&lines).contains("● Assistant"));
        assert!(!shown(&lines).contains("❯ You"));
        assert!(shown(&lines).contains("**You:**"));
        assert!(shown(&lines).contains("Done."));
    }

    #[test]
    fn plain_tool_label_in_prose_stays_visible() {
        let (lines, sections) = render("Tool: hammer", 80, None, None);
        assert!(sections.is_empty());
        assert!(shown(&lines).contains("Tool: hammer"));
    }
}
