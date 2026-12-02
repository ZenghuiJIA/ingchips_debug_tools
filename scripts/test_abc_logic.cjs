const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const ts = require('typescript');
const assert = require('node:assert/strict');
const root = path.resolve(__dirname, '..');
function moduleFromSource(file) {
  const text = ts.transpileModule(fs.readFileSync(path.join(root,file),'utf8'), { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 } }).outputText;
  const exports = {}; vm.runInNewContext(text, { exports, require, TextEncoder, TextDecoder, Uint8Array, console }); return exports;
}
const { TriggerMatcher, appendBoundedLog, appendBoundedLogBatch, hexToBytes, formatHexBytes, filterLogs, highlightParts, parseAnsiRuns, stripAnsi, highlightAnsiRuns, formatLogsForCopy } = moduleFromSource('src/utils/serialLog.ts');
const { deviceKey, reconnectCandidate } = moduleFromSource('src/utils/deviceIdentity.ts');
const { statistics, samplesCsv, parseSamplesCsv, extremaDecimation, compareRuns } = moduleFromSource('src/utils/captureAnalysis.ts');
const { protocolHilDocument, exampleProtocol } = moduleFromSource('src/utils/protocol.ts');
let count = 0;
function test(name, fn) { fn(); count++; console.log('PASS ' + name); }
test('trigger split/coalesced responses retain independent rule cursors', () => {
  const matcher = new TriggerMatcher();
  const rules = ['BOOT','DONE'].map((p,i) => ({ id: String(i), enabled:true, matchType:'contains',matchPattern:p,hits:0,mode:'continuous' }));
  assert.equal(matcher.feed('BO',rules).length,0);
  assert.equal(matcher.feed('OT\nDONE\nBOOT\n',rules).length,3);
  assert.equal(rules[0].hits,2); assert.equal(rules[1].hits,1);
  assert.equal(matcher.feed('',rules).length,0);
});
test('trigger configuration change and reset never reuse old fragments', () => {
  const matcher = new TriggerMatcher(); const rules=[{id:'a',enabled:true,matchType:'contains',matchPattern:'OK',hits:0,mode:'continuous'}];
  matcher.feed('O',rules); matcher.reset(); assert.equal(matcher.feed('K',rules).length,0);
  rules[0].matchType='regex'; rules[0].matchPattern='.*?'; assert.throws(()=>matcher.feed('data',rules));
});
test('continuous no-newline display stays bounded and reports truncation', () => {
  let logs=[]; for(let i=0;i<500;i++) logs=appendBoundedLog(logs,{id:i,text:'X'.repeat(8000),type:'rx',timestamp:'t'});
  assert.ok(logs.reduce((n,x)=>n+x.text.length*2+128,0)<=1024*1024);
  logs=appendBoundedLog(logs,{id:999,text:'Z'.repeat(100000),type:'rx',timestamp:'t'});
  assert.ok(logs.at(-1).text.includes('截断'));
});
test('filter/highlight preserves raw text and rejects invalid regex', () => {
  const logs=[{id:1,text:'ERROR <script>alert(1)</script>',type:'rx'},{id:2,text:'normal',type:'rx'}];
  assert.equal(filterLogs(logs,'error','',false).length,1);
  assert.throws(()=>filterLogs([],'[','',true));
  assert.equal(highlightParts(logs[0].text,'ERROR').map(x=>x.text).join(''),logs[0].text);
});
test('reconnect uses unique USB identity and refuses duplicate/no serial IDs', () => {
  const a={port_name:'COM3',vid:1,pid:2,serial_number:'SN'};
  assert.equal(reconnectCandidate(deviceKey(a),[{...a,port_name:'COM9'}]).port_name,'COM9');
  assert.equal(reconnectCandidate(deviceKey(a),[a,{...a,port_name:'COM9'}]),null);
  assert.equal(deviceKey({...a,serial_number:null}),null);
});
test('timestamp CSV preserves sparse channels and quoted names', () => {
  const samples=[{t:1,channel:'temp,"A"',value:2,session:'one'},{t:4,channel:'B',value:7,session:'one'}];
  const parsed=parseSamplesCsv(samplesCsv(samples)); assert.equal(parsed[0].channel,samples[0].channel); assert.equal(parsed[1].t,4); assert.equal(parsed.length,2);
  assert.throws(()=>parseSamplesCsv('SampleIndex,CH0\n0,1'));
  assert.throws(()=>parseSamplesCsv('timestamp_ms,channel,value\n1,A,'));
});
test('statistics use original samples, population standard deviation and interval', () => {
  const samples=[1,2,3,4].map((value,t)=>({t,channel:'x',value}));
  const all=statistics(samples,0,3)[0]; assert.equal(all.mean,2.5); assert.equal(all.stddev,Math.sqrt(1.25)); assert.equal(all.peakToPeak,3);
  assert.equal(statistics(samples,1,2)[0].count,2); assert.throws(()=>statistics(samples,2,1));
});
test('display decimation preserves narrow spikes', () => {
  const points=Array.from({length:1000},(_,t)=>({t,channel:'x',value:t===501?100:0}));
  assert.ok(extremaDecimation(points,20).some(p=>p.value===100));
  assert.ok(Math.abs(statistics(points,0,999)[0].mean - .1) < 1e-12);
});
test('run comparison aligns anchors without fabricating missing channels', () => {
  const a=[{t:10,channel:'x',value:1},{t:20,channel:'x',value:3}];
  const b=[{t:110,channel:'x',value:2},{t:120,channel:'x',value:4}];
  assert.equal(compareRuns(a,b,0,10,10,110)[0].meanDelta,1);
});
test('HIL export freezes the protocol and keeps command parameters', () => {
  const p=JSON.parse(JSON.stringify(exampleProtocol)); const doc=protocolHilDocument('COM3',115200,p,{seq:1,value:0,status:0},{seq:1},500);
  p.name='edited'; assert.notEqual(doc.steps[0].params.protocol.name,p.name); assert.equal(doc.steps[0].action,'protocol_request'); assert.equal(doc.steps[0].timeout_ms,500);
});
test('actual serial worker preserves HEX byte boundaries across RX chunks', () => {
  const messages = [];
  const worker = { postMessage: message => messages.push(message) };
  const code = ts.transpileModule(fs.readFileSync(path.join(root, 'src/workers/serialParser.worker.ts'), 'utf8'), {
    compilerOptions: { target: ts.ScriptTarget.ES2022 },
  }).outputText;
  vm.runInNewContext(code, { self: worker, TextDecoder, Uint8Array });
  for (const rawBytes of [new Uint8Array([0x0A]), new Uint8Array([0xBC, 0xDE])]) {
    worker.onmessage({ data: { rawBytes, mode: 'hex', timestamp: 't' } });
  }
  let logs = [];
  for (const [id, message] of messages.entries()) logs = appendBoundedLog(logs, { id, text: message.text, type: 'rx', timestamp: 't' });
  assert.equal(logs.map(row => row.text).join(''), '0A BC DE ');
});
test('ANSI parser renders SGR colors, spans search highlights, strips control codes and formats clean copies', () => {
  const sample = '\x1b[1;31mERR\x1b[0m: \x1b[32mOK\x1b[0m \x1b[38;5;214m256\x1b[0m \x1b[38;2;12;34;56mRGB\x1b[0m\x1b[K\r\n';
  assert.equal(stripAnsi(sample), 'ERR: OK 256 RGB\r\n');
  const { runs } = parseAnsiRuns(sample);
  assert.equal(runs[0].text, 'ERR');
  assert.equal(runs[0].bold, true);
  assert.equal(runs[0].fg, '#fb7185');
  assert.equal(runs[2].fg, '#10b981');
  assert.equal(runs[6].fg, 'rgb(12, 34, 56)');

  // Cross-session ANSI state carry-over resets cleanly at session boundaries.
  const multi = parseAnsiRuns('\x1b[33mwarn ', undefined);
  const cont = parseAnsiRuns('continued\x1b[0m plain', multi.endState);
  assert.equal(cont.runs[0].fg, '#f59e0b');
  assert.equal(cont.runs[1].fg, undefined);

  // Filter & highlight operate cleanly over visible text without ANSI corruption.
  const ansiLogs = [
    { id: 1, timestamp: '10:00:00', text: '\x1b[31mERR\x1b[0m: timeout\r\n', type: 'rx', sessionId: 's1' },
    { id: 2, timestamp: '10:00:01', text: '\x1b[32mPASS\x1b[0m\n', type: 'rx', sessionId: 's1' },
  ];
  assert.equal(filterLogs(ansiLogs, 'ERR: timeout', '', false).length, 1);
  const hl = highlightAnsiRuns('\x1b[31mERR\x1b[0m: timeout', 'ERR: time');
  assert.equal(hl.filter(p => p.mark).map(p => p.text).join(''), 'ERR: time');
  assert.equal(hl[0].fg, '#f43f5e');

  // Copy formatting strips ANSI escapes and avoids double blank newlines across chunks.
  assert.equal(
    formatLogsForCopy(ansiLogs, true),
    '[10:00:00] [RX] ERR: timeout\n[10:00:01] [RX] PASS'
  );
  assert.equal(formatLogsForCopy(ansiLogs, false), 'ERR: timeout\nPASS');

  // Different sessionId values never coalesce partial RX lines across close/reopen.
  let merged = appendBoundedLog([], { id: 1, timestamp: 't1', text: 'Boot>', type: 'rx', sessionId: 's1' });
  merged = appendBoundedLog(merged, { id: 2, timestamp: 't2', text: 'Ready\n', type: 'rx', sessionId: 's2' });
  assert.equal(merged.length, 2);
});
test('appendBoundedLogBatch & fast hex helpers stay bounded and linear under 5000-event bursts', () => {
  const burst = Array.from({ length: 5000 }, (_, i) => ({
    id: i + 1,
    timestamp: 't',
    text: `line-${i}\n`,
    type: 'rx',
    sessionId: 'burst',
  }));
  const batched = appendBoundedLogBatch([], burst);
  assert.equal(batched.length, 1200);
  assert.equal(batched[0].text, 'line-3800\n');
  assert.equal(batched[1199].text, 'line-4999\n');

  assert.equal(JSON.stringify(Array.from(hexToBytes('0aBcFf'))), '[10,188,255]');
  assert.equal(formatHexBytes('0aBcFf'), '0A BC FF ');
});
console.log(`${count} ABC frontend regression checks passed; no hardware accessed.`);
