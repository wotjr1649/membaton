"""Verify the archived shared conversation and its local document assets."""
import csv
import hashlib
import json
import re
import struct
from html.parser import HTMLParser
from pathlib import Path
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parent.parent
BASE = ROOT / 'docs' / 'shared-chat'


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def check(condition, message):
    if not condition:
        raise AssertionError(message)


def message_text(message):
    content = message['content']
    if content['content_type'] == 'text':
        return '\n'.join(content['parts'])
    if content['content_type'] == 'code':
        return content['text']
    return json.dumps(content, ensure_ascii=False, indent=2)


raw = (BASE / 'source/conversation.json').read_bytes()
data = json.loads(raw)
report = json.loads((BASE / 'source/verification.json').read_text(encoding='utf-8'))
index = json.loads((BASE / 'source/message-index.json').read_text(encoding='utf-8'))
visuals = json.loads((BASE / 'source/visual-index.json').read_text(encoding='utf-8'))
check(sha(raw) == report['source_sha256'], 'Source hash mismatch')
check(len(raw) == report['source_bytes'], 'Source size mismatch')
nodes = data['linear_conversation']
check(len(nodes) == len(data['mapping']) == 246, 'Node count mismatch')
check(all(n == data['mapping'][n['id']] for n in nodes), 'Node mapping mismatch')
check(nodes[-1]['id'] == data['current_node'], 'Current node mismatch')
pending = [data]
image_records = 0
while pending:
    value = pending.pop()
    if isinstance(value, dict):
        image_records += int(value.get('content_type') in ('image_asset_pointer', 'multimodal_text', 'image_url') or 'asset_pointer' in value or 'image_url' in value)
        pending.extend(value.values())
    elif isinstance(value, list):
        pending.extend(value)
check(image_records == 0, 'Unexpected image attachment requires preservation')
check(len(index) == 245, 'Message index count mismatch')
check(sum(m['visible_text'] for m in index) == 23, 'Visible message count mismatch')
full = (BASE / 'full-record.md').read_text(encoding='utf-8')
conversation = (BASE / 'conversation.md').read_text(encoding='utf-8')
check(len(re.findall(r'^## M\d{3}\b', full, re.M)) == 246, 'Full record node sections mismatch')
check(len(re.findall(r'^## M\d{3}\b', conversation, re.M)) == 23, 'Conversation sections mismatch')
for record in index:
    message = nodes[record['linear_index']-1]['message']
    canonical = json.dumps(message['content'], ensure_ascii=False, sort_keys=True, separators=(',', ':'))
    check(sha(canonical.encode()) == record['content_sha256'], 'Content hash mismatch')
    text = message_text(message)
    stored = (BASE / 'messages' / (record['number']+'.txt')).read_bytes()
    check(stored == text.encode('utf-8'), 'Message bytes mismatch: '+record['number'])
    check(sha(stored) == record['text_sha256'], 'Message text hash mismatch')
    check(text in full, 'Message missing from full record')
    if record['visible_text']:
        check(text in conversation, 'Visible message missing from conversation')
with (BASE/'source/message-index.csv').open(encoding='utf-8', newline='') as stream:
    rows = list(csv.DictReader(stream))
check([r['node_id'] for r in rows] == [r['node_id'] for r in index], 'CSV order mismatch')
check(sum(len(v['occurrences']) for v in visuals) == 16 and len(visuals) == 8, 'Visual counts mismatch')
for visual in visuals:
    original = (BASE / visual['source']).read_bytes()
    check(sha(original) == visual['original_sha256'], 'SVG original hash mismatch')
    for occurrence in visual['occurrences']:
        text = (BASE / 'messages' / (occurrence['message']+'.txt')).read_text(encoding='utf-8')
        check(text[occurrence['start']:occurrence['end']] == original.decode('utf-8'), 'SVG source occurrence mismatch')
svg_paths = list((BASE / 'assets').glob('*.svg'))
check(len(svg_paths) == 13, 'Rendered SVG count mismatch')
for path in svg_paths:
    root = ET.fromstring(path.read_text(encoding='utf-8'))
    check(root.tag.endswith('svg'), 'Invalid SVG root')
    for element in root.iter():
        check(element.tag.split('}')[-1] not in ('script','foreignObject','iframe'), 'Active SVG element')
        check(not any(k.lower().startswith('on') for k in element.attrib), 'SVG event handler')


class ArchiveParser(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.in_pre = False
        self.pre = []
        self.current = []

    def handle_starttag(self, tag, attrs):
        if tag == 'pre':
            self.in_pre = True
            self.current = []

    def handle_endtag(self, tag):
        if tag == 'pre':
            self.in_pre = False
            self.pre.append(''.join(self.current))

    def handle_data(self, data):
        if self.in_pre:
            self.current.append(data)


parser = ArchiveParser()
parser.feed((BASE / 'archive.html').read_text(encoding='utf-8'))
check(len(parser.pre) == 245, 'HTML message count mismatch')
check(sorted(sha(p.encode()) for p in parser.pre) == sorted(r['text_sha256'] for r in index), 'HTML message content mismatch')
for path in (ROOT/'README.md', BASE/'README.md', BASE/'analysis.md', BASE/'visuals.md', BASE/'verification.md'):
    text = path.read_text(encoding='utf-8')
    for link in re.findall(r'\]\(([^)]+)\)', text):
        if not link.startswith(('http://','https://','#')):
            check((path.parent/link.split('#')[0]).exists(), f'Broken local link in {path.name}: {link}')
for file in ('visual-gallery.png','membaton-architecture.png'):
    image = (BASE/'assets'/file).read_bytes()
    check(image[:8] == b'\x89PNG\r\n\x1a\n', 'Invalid PNG: '+file)
    width, height = struct.unpack('>II', image[16:24])
    check(width > 0 and height > 0, 'Invalid PNG dimensions')
print('PASS: 246 nodes, 245 message contents, 23 visible texts, 16 SVG occurrences, 13 SVG files, 2 PNG files, HTML contents and authored links.')
