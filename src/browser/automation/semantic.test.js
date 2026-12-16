// node --test semantic.test.js (sandboxed headless Chromium, no desktop input)
const assert = require('node:assert/strict');
const {spawn} = require('node:child_process');
const {mkdtempSync, readFileSync, rmSync, writeFileSync} = require('node:fs');
const {tmpdir} = require('node:os');
const {join} = require('node:path');
const test = require('node:test');

const script = readFileSync(join(__dirname, 'semantic.js'), 'utf8');

test('references, isolated lookups and bounded redacted content', async t => {
    const home = mkdtempSync(join(tmpdir(), 'semantic-'));
    const chrome = spawn('chromium', ['--headless', '--remote-debugging-pipe',
        '--host-resolver-rules=MAP * ~NOTFOUND', '--password-store=basic',
        '--disable-background-networking', '--no-first-run', `--user-data-dir=${home}/profile`], {
        env: {...process.env, HOME:home, XDG_RUNTIME_DIR:home},
        stdio: ['ignore', 'ignore', 'inherit', 'pipe', 'pipe'],
    });
    t.after(async () => {
        if (chrome.exitCode === null) {
            const exited = new Promise(resolve => chrome.once('exit', resolve));
            chrome.kill();
            await exited;
        }
        rmSync(home, {recursive:true, force:true, maxRetries:3});
    });
    let pending, sessionId, id = 0, buffer = '';
    chrome.stdio[4].setEncoding('utf8').on('data', chunk => {
        const messages = (buffer + chunk).split('\0');
        buffer = messages.pop();
        for (const message of messages) {
            const response = JSON.parse(message);
            if (response.id === id) pending(response);
        }
    });
    async function send(method, params = {}) {
        const response = await new Promise(resolve => {
            pending = resolve;
            chrome.stdio[3].write(JSON.stringify({id:++id, method, params, sessionId}) + '\0');
        });
        assert.equal(response.error, undefined, JSON.stringify(response.error));
        return response.result;
    }
    const {targetId} = await send('Target.createTarget', {url:'about:blank'});
    ({sessionId} = await send('Target.attachToTarget', {targetId, flatten:true}));
    async function run(args) {
        const {frameTree} = await send('Page.getFrameTree');
        const {executionContextId} = await send('Page.createIsolatedWorld', {
            frameId:frameTree.frame.id, worldName:'herdr.semantic.v1',
        });
        if (args.op === 'upload') {
            return send('Runtime.callFunctionOn', {executionContextId,
                functionDeclaration:script, arguments:[{value:args}], objectGroup:'herdr-upload'});
        }
        const result = await send('Runtime.evaluate', {contextId:executionContextId,
            expression:`(${script})(JSON.parse(${JSON.stringify(JSON.stringify(args))}))`, returnByValue:true});
        assert.equal(result.exceptionDetails, undefined, result.result.description);
        return result.result.value;
    }
    await send('Runtime.evaluate', {expression:`
        document.body.innerHTML = '<h1>Hi</h1><button>Save</button><label>PIN<input type=password value=secret></label><textarea>secret</textarea><div hidden>secret</div>';
        Element.prototype.getBoundingClientRect = () => {throw 1};
        document.body.insertAdjacentHTML('beforeend', '<div style="visibility:hidden">secret</div>');
        document.body.append('x'.repeat(100000));
        document.body.insertAdjacentHTML('beforeend', '<button>After</button>');`});

    const snapshot = await run({op:'snapshot', annotate:true});
    assert.equal(snapshot.truncated, true);
    assert.ok(snapshot.text.length <= 16384);
    assert.doesNotMatch(JSON.stringify(snapshot), /secret/);
    assert.ok(snapshot.elements.some(item => item.name === 'After'));
    const password = snapshot.elements.find(item => item.type === 'password');
    assert.doesNotMatch((await run({op:'html',ref:password.ref})).html,/secret/);
    const button = snapshot.elements.find(item => item.name === 'Save');
    assert.equal(button.role, 'button');
    assert.ok(snapshot.elements.some(item => item.name === 'PIN' && item.role === 'textbox'));
    const ref = button.ref;
    assert.ok(ref.length >= 32);
    await send('HeapProfiler.collectGarbage');
    assert.deepEqual(await run({op:'visible', ref}), {visible:true});
    assert.ok((await run({op:'bounds', ref})).width > 0);
    await send('Runtime.evaluate', {expression:`document.querySelector('button').outerHTML='<button>Save</button>'`});
    assert.match((await run({op:'inspect', ref})).error, /stale/i);
    assert.deepEqual(await run({op:'visible', ref}), {visible:false});
    assert.match((await run({op:'visible', ref:'unknown'})).error, /stale/i);
    assert.notEqual((await run({op:'snapshot'})).elements.find(item => item.name === 'Save').ref, ref);

    await send('Runtime.evaluate', {expression:`document.body.innerHTML =
        '<input type=file><input type=checkbox><input value=before><select><option>A</option><option>B</option></select>'`});
    const [file, check, field, select] = (await run({op:'snapshot'})).elements;
    assert.equal((await run({op:'check',ref:check.ref,checked:true})).checked, true);
    assert.equal((await run({op:'select',ref:select.ref,value:'B'})).ok, true);
    assert.equal((await run({op:'fill',ref:field.ref})).ok, true);
    await send('Input.insertText',{text:'after'});
    assert.equal((await send('Runtime.evaluate',{expression:'document.activeElement.value'})).result.value,'after');

    const point = await run({op:'point',ref:check.ref});
    assert.ok(point.x > 0 && point.y > 0);
    await send('Input.dispatchMouseEvent', {...point,type:'mousePressed',button:'left',clickCount:1});
    const release = await run({op:'point',ref:check.ref,release:true});
    await send('Input.dispatchMouseEvent', {...release,type:'mouseReleased',button:'left',clickCount:1});
    assert.equal((await run({op:'inspect',ref:check.ref})).checked,false);

    assert.ok((await run({op:'upload',ref:field.ref})).exceptionDetails);
    const path = join(home,'approved.txt');
    writeFileSync(path,'sample');
    const {result} = await run({op:'upload',ref:file.ref});
    assert.equal(result.subtype,'node');
    await send('DOM.setFileInputFiles',{objectId:result.objectId,files:[path]});
    await send('Runtime.releaseObjectGroup',{objectGroup:'herdr-upload'});
    const actual = await send('Runtime.evaluate',{expression:`document.querySelector('input').files[0].name`});
    assert.equal(actual.result.value,'approved.txt');
    await send('Runtime.evaluate', {expression:`document.querySelector('input').webkitdirectory=true`});
    assert.ok((await run({op:'upload',ref:file.ref})).exceptionDetails);

    await send('Runtime.evaluate', {expression:`document.body.innerHTML='<main style="display:inline-block"><button>test</button></main>'`});
    const [container] = (await run({op:'snapshot'})).elements;
    assert.match((await run({op:'point',ref:container.ref})).error,/another control/);
    await send('Runtime.evaluate', {expression:`document.body.innerHTML='<button>test</button>'.repeat(300)`});
    const many = await run({op:'snapshot'});
    assert.equal(many.elements.length,256);
    assert.equal(many.truncated,true);
    assert.equal(new Set(many.elements.map(item => item.ref)).size,256);
});
