// Isolated WebKit regression. The page uses its real event handlers, with
// synthetic replies, no external resources and no operating-system input.
import AppKit
import WebKit

@MainActor
final class ConversationCheck: NSObject, WKNavigationDelegate, WKScriptMessageHandler {
    let view: WKWebView

    override init() {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.preferences.javaScriptCanOpenWindowsAutomatically = false
        view = WKWebView(frame: NSRect(x: 0, y: 0, width: 760, height: 640), configuration: config)
        super.init()
        view.configuration.userContentController.add(self, name: "check")
        view.navigationDelegate = self
    }

    func run(_ root: URL) throws {
        let index = try String(contentsOf: root.appendingPathComponent("index.html"), encoding: .utf8)
        let script = try String(contentsOf: root.appendingPathComponent("app.js"), encoding: .utf8)
        let css = try String(contentsOf: root.appendingPathComponent("styles.css"), encoding: .utf8)
        let controls = """
        const SpeechStub = class {
          start() {
            window.recognizer = this;
            window.voiceStarts = (window.voiceStarts || 0) + 1;
            // Save callbacks as if already queued before the app detached them.
            this.deliver = this.onresult.bind(this);
            this.finish = this.onend.bind(this);
            if (window.failVoiceStart) throw Error('Synthetic start failure');
            if (!window.deferVoiceStart) this.onstart?.({});
          }
          stop() { this.stopped = true; }
          abort() { this.aborted = true; }
        };
        window.SpeechRecognition = window.webkitSpeechRecognition = SpeechStub;
        Object.defineProperty(navigator, 'clipboard', {value:Object.freeze({
          writeText:async text=>{ window.mcpCopies=(window.mcpCopies||0)+1;window.mcpText=text; }
        })});
        localStorage.setItem('slipstream_mode','background');
        localStorage.setItem('slipstream_target','Test panel');
        window.settingsCounter = 0;
        const answer = (data, ok = true) => {
          const status = data?.status?.selected_envelope ? data.status : data;
          if (status?.selected_envelope && ok && !window.noReceipt) {
            window.settingsTag = '124a5c27-dccc-40c7-b942-' + String(++window.settingsCounter).padStart(12, '0');
            status.settings_revision = window.settingsTag;
          }
          return {ok,json:async()=>structuredClone(data)};
        };
        const interval = window.setInterval.bind(window);
        window.setInterval = (fn, ms, ...args) => {
          if (ms === 150) window.liveTick = () => fn(...args);
          return interval(fn, ms, ...args);
        };
        const schedule = window.setTimeout.bind(window);
        window.setTimeout = (fn, ms, ...args) => {
          if (ms === 650 && window.captureMissionPoll) {
            window.pollMission = () => fn(...args);
            return -4;
          }
          if (ms === 3000 && window.captureWindowDeadline) {
            window.windowDeadline = () => fn(...args);
            return -3;
          }
          if (ms === 180) { window.startPoll = () => fn(...args); return -1; }
          if (ms === 260) { window.repolled = true; window.nextPoll = () => fn(...args); return -2; }
          return schedule(fn, ms, ...args);
        };
        const hold = key => new Promise((resolve,reject) => {
          if (window[key]) throw Error('Concurrent ' + key);
          window[key] = {resolve, reject};
        });
        window.catalogReads = [];
        window.fetch = async (path, init) => {
          if (path === '/api/barge-in') {
            window.stopCount = (window.stopCount || 0) + 1;
            window.didStop = true;
            if (window.stopQueue?.length) return hold(window.stopQueue.shift());
            if (window.stopReceipt) return answer(window.stopReceipt);
            return answer({stopped:true,release:{released:true,message:'Keys released'}});
          }
          if (path === '/api/thread') return hold('restore');
          if (path === '/api/credentials/status') return hold('initialSettings');
          if (path === '/api/auth/chatgpt') {
            window.accountChoice = JSON.parse(init.body).method;
            return hold('accountWrite');
          }
          if (path === '/api/credentials/decision-model') {
            const decision = JSON.parse(init.body);
            window.decisionSaves = (window.decisionSaves || 0) + 1;
            window.lastDecision = decision;
            if (window.holdDecision) return hold('decisionWrite');
            return answer({selected_envelope:window.savedEnvelope || 'local',
              system1_mode:decision.mode, system1_dialect:decision.dialect});
          }
          if (path === '/api/credentials/decision-model/test') {
            window.lastDecisionTest = JSON.parse(init.body);
            window.decisionProbes = (window.decisionProbes || 0) + 1;
            if (window.holdDecisionTest) return hold('pendingDecisionTest');
            return answer({ok:true,message:'Decision connected'});
          }
          if (path === '/api/credentials/test') {
            window.lastProbe = JSON.parse(init.body);
            return hold('connectionRequest');
          }
          if (path === '/api/credentials/local') {
            window.localWriteBody = JSON.parse(init.body);
            return hold('localWrite');
          }
          if (path === '/api/credentials/remote') {
            window.remoteRequests = (window.remoteRequests || 0) + 1;
            return hold('remoteWrite');
          }
          if (path === '/api/credentials/api-key') return hold('keyWrite');
          if (path === '/api/credentials/select') {
            const choice = JSON.parse(init.body);
            window.lastSelection = choice;
            window.selections ||= [];
            window.selections.push(choice.envelope);
            if (window.holdSelection) return hold('modelSelection');
            window.savedEnvelope = choice.envelope;
            if (choice.provider === 'local') return answer({selected_envelope:'local',local_model:choice.model});
            return answer({selected_envelope:choice.envelope,active_provider:choice.provider || 'openai',active_model:'test-openai',
              saved_keys:{openai:'Example'},remote_model:'test-server'});
          }
          if (path.startsWith('/api/providers/models?')) {
            const params = new URL(path, 'http://127.0.0.1').searchParams;
            const provider = params.get('provider');
            window.lastCatalogTag = params.get('settings_revision');
            window.catalogReads.push(provider);
            if (window.holdDiscovery && provider === 'remote') return hold('discoveryRequest');
            if (provider === 'local') {
              if (window.holdLocalScan) return hold('localDiscovery');
              const ids = window.localWriteBody?.server_url ? ['server-model'] : ['first-listed','auto','Automatic'];
              return answer({selected_model:'',models:ids.map(id=>({id,label:id,note:'Detected'}))});
            }
            return answer({},false);
          }
          if (path === '/api/thread/clear') return hold('resetRequest');
          if (path === '/api/execute') {
            window.commandCount = (window.commandCount || 0) + 1;
            window.sent = JSON.parse(init.body);
            return hold('commandRequest');
          }
          if (path === '/api/execution/status') return hold('statusRequest');
          if (path === '/api/system/permissions/open') {
            if (window.deferPermission) return hold('latePermission');
            (window.permissionVisits ||= []).push(JSON.parse(init.body).pane);
            return answer({},false);
          }
          if (path === '/api/missions/control') {
            window.control = JSON.parse(init.body);
            return hold('controlRequest');
          }
          if (path === '/api/missions/status') {
            if (window.holdTaskStatus) return hold('taskStatus');
            return answer({mission:null});
          }
          if (path === '/api/system/windows') {
            if (window.windowReplies?.length) {
              window.lookupSignal = init?.signal;
              return hold(window.windowReplies.shift());
            }
            return answer({apps:window.fixtureApps || ['Test panel']});
          }
          return answer({},false);
        };
        """
        let panel = index
            .replacingOccurrences(of: "<head>", with: """
            <head><meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'">
            """)
            .replacingOccurrences(of: "<link rel=\"stylesheet\" href=\"/styles.css\" />", with: "<style>\(css)</style>")
            .replacingOccurrences(of: "<script src=\"/app.js\"></script>", with: "<script>\(controls)</script><script>\(script)</script>")
        guard panel.contains("window.SpeechRecognition ="), panel.contains("default-src 'none'") else { exit(2) }
        view.loadHTMLString(panel, baseURL: URL(string: "http://127.0.0.1:1/"))
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        let scenarios = """
        (async () => {
          const check = (v, name) => { if (!v) throw Error(name); };
          const by = id => document.getElementById(id);
          const mode = window.slipstreamSetWindowMode;
          const visible = id => !by(id).classList.contains('hidden');
          const list = by('activity-list');
          const rows = () => Array.from(list.querySelectorAll('.thread-turn'));
          const flush = async () => { for(let n=0;n<24;n++) await Promise.resolve(); };
          const send = prompt => {
            const bar = document.documentElement.dataset.windowMode === 'bar';
            const field = by(bar?'bar-input':'composer-input');
            field.value = prompt;
            field.dispatchEvent(new Event('input', {bubbles:true}));
            by(bar?'bar-run-btn':'run-btn').click();
          };
          const release = async (name,data,ok=true) => {
            const p = window[name];
            check(p, 'Expected ' + name);
            window[name] = null;
            if (data === null) p.reject(Error('Offline fixture'));
            else p.resolve(answer(data,ok));
            await flush();
          };
          const reset = by('clear-history-btn');
          const commandButtons = blocked => [reset, by('run-btn'), by('bar-run-btn')]
            .every(button => button.disabled===blocked);
          const starting = () => commandButtons(true) && reset.textContent==='Starting…' &&
            reset.getAttribute('aria-busy')==='true' && by('run-btn').textContent==='Run';
          const available = () => commandButtons(false) && reset.textContent==='New thread' &&
            !reset.hasAttribute('aria-busy');
          const action = by('bar-toast-action');
          const secondary = by('bar-toast-secondary');
          const message = by('bar-toast-text');
          const turns = Array.from({length:40},(_,i)=>({
            role: i%2?'assistant':'user', text:i%2?'repeated <reply>':'check',
            actions: i%2?['click @e2']:[], status:i%2?'done':null
          }));
          const reply = thread => ({thread,summary:'Private test reply',dsl_plan:['click @e2'],elapsed_ms:18});
          const repeat = () => check(rows().length === 40 && rows().every((r,i) =>
              r.dataset.idx===String(i)) && list.querySelectorAll('.thread-followup-btn').length===1, 'thread structure');

          check(window.SpeechRecognition === SpeechStub && window.webkitSpeechRecognition === SpeechStub, 'speech isolation');
          mode('full');
          const nav = page => document.querySelector('.nav-link[data-view="'+page+'"]').click();
          const catalogs = (...expected) => {
            const seen = window.catalogReads.splice(0);
            check(JSON.stringify(seen)===JSON.stringify(expected),
                  'catalogs expected '+JSON.stringify(expected)+' got '+JSON.stringify(seen));
          };
          nav('models');
          await flush();
          catalogs();
          nav('home');
          await release('initialSettings',{selected_envelope:'local',active_provider:'anthropic',
            codex_cli_available:true,claude_connected:true,chatgpt_connected:true,chatgpt_method:'oauth',
            system1_enabled:true,system1_base_url:'https://decision.example.invalid/v1',system1_model:'test-decision'});
          catalogs();
          // Rejected instructions must never become replayable activity or thread entries.
          const beforePrivate = list.textContent;
          for (const [surface, rejected] of [['full','Password fixture marker'],['bar','CREDENTIAL fixture marker']]) {
            mode(surface);
            send(rejected);
            await flush();
            const feedback = surface==='bar' ? message : by('notice-text');
            check(!window.commandRequest && !by(surface==='bar'?'bar-input':'composer-input').value &&
                  feedback.textContent.includes('directly') && !feedback.textContent.includes('marker'),
                  'blocked text stays out of requests and notices');
            mode('full');
            check(list.textContent===beforePrivate && !list.querySelector('.activity-row,.thread-turn'),
                  'no blocked text in replayable activity');
          }
          nav('models');
          await flush();
          catalogs('local');
          // Disclosure state must be correct on the first layout, including when the
          // document timeline pauses. Check both opening and closing while visible.
          const compare = by('model-comparison'), summaryToggle = compare.querySelector('summary');
          const angle = () => new DOMMatrixReadOnly(getComputedStyle(summaryToggle,'::before').transform).b;
          check(!compare.open && angle() < -0.7, 'comparison starts closed');
          summaryToggle.click();
          check(compare.open && angle() > 0.7, 'comparison arrow opens immediately');
          summaryToggle.click();
          check(!compare.open && angle() < -0.7, 'comparison arrow closes immediately');
          check(window.lastCatalogTag===window.settingsTag,'model discovery uses the displayed destination');
          const localMenu = () => by('local-model-picker-menu');
          const localTitle = () => by('local-model-picker-btn').querySelector('.model-picker-title').textContent;
          const selectedLocal = () => [...localMenu().querySelectorAll('[aria-selected="true"]')].map(el=>el.dataset.modelId);
          const chooseLocal = async id => {
            by('local-model-picker-btn').click();
            localMenu().querySelector('[data-model-id="'+id+'"]').click();
            await flush();
            const choice = window.lastSelection;
            check(choice.envelope==='local' && choice.provider==='local' && choice.model===id &&
              !('local_server_url' in choice) && !('server_url' in choice), 'model selection independent of server');
            check(selectedLocal().length===1 && selectedLocal()[0]===id, 'one explicit local selection');
          };
          check(localTitle()==='Automatic' && selectedLocal().length===1 && selectedLocal()[0]==='' &&
            localMenu().textContent.includes('first-listed') && by('scan-local-btn').textContent==='Scan local servers',
            'unconfigured model does not select the first discovered ID');
          await chooseLocal('Automatic');
          check(by('local-model-picker-btn').textContent.includes('Explicit model ID'), 'literal Automatic is an ID');
          await chooseLocal('auto');
          check(localTitle()==='auto','literal auto is an ID');
          catalogs();
          window.holdLocalScan = true;
          by('scan-local-btn').click();
          await flush();
          catalogs('local');
          window.holdLocalScan = false;
          const localUrl = 'http://127.0.0.1:7321/v1';
          const saveLocalUrl = async (url, model) => {
            by('local-url-input').value = url;
            by('save-local-btn').click();
            await flush();
            check(window.localWriteBody.server_url===url && !('model' in window.localWriteBody),
              'address-only save preserves the selected model');
            await release('localWrite',{status:{selected_envelope:'local',local_server_url:url,local_model:model}});
            catalogs('local');
          };
          await saveLocalUrl(localUrl,'auto');
          check(by('scan-local-btn').textContent==='Scan this server' && by('local-url-hint').textContent.includes('Clear') &&
            localTitle()==='auto' && localMenu().textContent.includes('server-model') &&
            !localMenu().textContent.includes('first-listed'), 'saved-server scan with explicit model');
          by('local-url-input').value = localUrl + '/draft';
          await release('localDiscovery',{models:[{id:'obsolete',label:'Obsolete'}]});
          check(by('local-url-input').value===localUrl + '/draft' && localMenu().textContent.includes('server-model') &&
            !localMenu().textContent.includes('Obsolete'), 'late automatic scan cannot overwrite a server or draft');
          by('local-url-input').value = localUrl;
          await chooseLocal('');
          check(localTitle()==='Automatic' && by('local-url-input').value===localUrl, 'automatic model keeps server');
          catalogs();
          await saveLocalUrl('','');
          check(by('scan-local-btn').textContent==='Scan local servers' && localMenu().textContent.includes('first-listed') &&
            localTitle()==='Automatic', 'clearing URL restores discovery');
          nav('home');
          const diagnostic = () => by('diag-tbody').textContent;
          check(!diagnostic().trim() && by('diag-table')?.hidden, 'no preset measurements');
          const last = () => document.querySelector('#connection-results [data-route="local"]');
          check(Boolean(by('budget-cap-input')) && Boolean(by('idle-toggle-btn')) && by('settings-budget-desc').textContent.includes('estimated cloud spend'), 'live budget and idle guard controls present');
          by('model-comparison').open = true;
          await flush();
          check(last().textContent==='Not tested' && !window.connectionRequest, 'comparison never calls a provider');
          const probe = {ok:true,envelope:'local',provider:'local',model:'<test-model>',latency_ms:43,
                         endpoint:'auto-detect loopback (127.0.0.1)'};
          const testLocal = () => by('test-conn-btn-local').click();
          testLocal();
          check(window.lastProbe.settings_revision===window.settingsTag, 'test uses confirmed route');
          check(window.lastProbe.provider==='local' && !('model' in window.lastProbe),
            'automatic connection test leaves model choice to the engine');
          check(last().textContent==='Testing…', 'no provisional duration');
          await release('connectionRequest',probe);
          check(last().textContent==='43 ms<test-model>' && !last().querySelector('test-model'), 'actual tested ID and time');
          for (const reply of [{ok:false}, {provider:'remote'}, {endpoint:'elsewhere'}, {latency_ms:-1}, {model:' '}, {latency_ms:null}]) {
            testLocal();
            await release('connectionRequest',{...probe,...reply});
            check(last().textContent==='Test failed','failed or unverified test never keeps an old time');
          }
          testLocal();
          const oldTest = window.connectionRequest;
          window.connectionRequest = null;
          document.querySelector('.model-option[data-model="remote"]').click();
          await flush();
          document.querySelector('.model-option[data-model="local"]').click();
          await flush();
          testLocal();
          await release('connectionRequest',{...probe,latency_ms:0});
          oldTest.resolve(answer(probe));
          await flush();
          check(last().textContent==='<1 ms<test-model>', 'stale reply cannot overwrite a submillisecond result');
          const pickRoute = async key => {
            document.querySelector('.model-option[data-model="'+key+'"]').click();
            await flush();
          };
          const lastFor = key => document.querySelector('#connection-results [data-route="'+key+'"]');
          const decisionTab = async selector => {
            document.querySelector('#decision-model-card '+selector).click();
            await flush();
          };
          catalogs('remote','local');
          const priorSelections = window.selections.length;
          check(!by('copy-mcp-btn').closest('[role="radiogroup"]'), 'MCP outside the model picker');
          by('copy-mcp-btn').click();
          await flush();
          check(window.mcpCopies===1 && window.mcpText==='slipstream mcp' &&
              priorSelections===window.selections.length && !window.accountWrite,
              'copying MCP setup preserves the active model');
          window.holdSelection = true;
          await pickRoute('subscription');
          await release('modelSelection',{selected_envelope:'subscription',codex_cli_available:false});
          nav('models');
          await flush();
          check(by('chatgpt-codex-btn').disabled, 'unavailable Codex setup is disabled');
          nav('home');
          send('Password fixture marker');
          check(!window.commandRequest && !by('composer-input').value &&
            !list.textContent.includes('fixture marker') && by('notice-text').textContent.includes('directly'),
            'blocked text is never restored as a draft during setup');
          send('Hold without an account');
          check(!window.commandRequest && by('notice-text').textContent.includes('Install Codex') &&
            !by('notice-text').textContent.includes('Use Codex') && by('composer-input').value==='Hold without an account',
            'blocked Codex route offers installation instead of a disabled control');
          by('composer-input').value='';
          window.holdSelection = false;
          await pickRoute('local');
          catalogs('local');
          window.holdSelection = true;
          await pickRoute('subscription');
          await release('modelSelection',{selected_envelope:'subscription',codex_cli_available:true});
          window.holdSelection = false;
          nav('models');
          await flush();
          catalogs();
          check(!by('chatgpt-oauth-btn') && !by('claude-connect-btn') && !!by('copy-mcp-btn') &&
                by('mcp-preview').textContent.includes('Preview only') && by('status-label').textContent==='Set up Codex',
                'MCP preview and legacy flags cannot imply a connected model');
          const setup = by('chatgpt-codex-btn');
          check(!setup.disabled, 'Codex setup available');
          const enabledFill = getComputedStyle(setup).backgroundColor;
          setup.disabled = true;
          check(getComputedStyle(setup).cursor !== 'pointer' &&
                getComputedStyle(setup).backgroundColor !== enabledFill, 'disabled setup has a distinct appearance');
          setup.disabled = false;
          by('chatgpt-codex-btn').click();
          await flush();
          check(window.accountChoice === 'codex' && by('status-label').textContent==='Saving…',
                'account selection serialized');
          await release('accountWrite',{ok:true,status:{selected_envelope:'subscription',codex_selected:true}});
          check(by('status-label').textContent==='ChatGPT via Codex' && !!by('chatgpt-disconnect-btn'),
                'only verified selection enables Codex');
          by('chatgpt-disconnect-btn').click();
          await flush();
          check(window.accountChoice === 'disconnect','disconnect requested');
          await release('accountWrite',{ok:true,status:{selected_envelope:'subscription',codex_selected:false}});
          check(by('status-label').textContent==='Set up Codex' && !!by('chatgpt-codex-btn'),
                'disconnect retains explicit inactive route');
          by('chatgpt-codex-btn').click();
          await flush();
          await release('accountWrite',{ok:false,error:'Synthetic account unavailable'},false);
          check(by('status-label').textContent==='Check model' &&
                by('notice-text').textContent.includes('Synthetic account unavailable'),'failed subscription stays unconfirmed');
          await pickRoute('local');
          catalogs('local');
          nav('home');
          const numChoices = window.selections.length;
          await decisionTab('[data-s1-mode="api"]');
          check(by('status-label').textContent==='Local + Decision API', 'independent decision API shown with local main model');
          const decision = by('decision-model-card');
          const selectedChoices = kind => [...decision.querySelectorAll('[data-s1-'+kind+']')].filter(b =>
            b.getAttribute('aria-pressed')==='true').map(b=>b.getAttribute('data-s1-'+kind));
          check(selectedChoices('mode').join()==='api' && selectedChoices('dialect').join()==='openai_chat' &&
            !selectedChoices('preset').length && !decision.querySelector('[role="tablist"]'),
            'decision mode and protocol expose only the current selection');
          check(by('decision-api-data').textContent.includes('control labels') &&
            by('decision-api-data').textContent.includes('Charges'), 'disclose decision API data and potential cost');
          check(by('s1-api-key-input').placeholder==='Key if required',
            'keyless setup does not promise to share an unrelated key');
          await decisionTab('[data-s1-dialect]');
          window.holdDecision = true;
          await decisionTab('[data-s1-mode="local"]');
          check(window.decisionWrite && window.lastDecision.mode==='local' &&
            by('s1-test-btn').disabled && by('s1-save-api-btn').disabled, 'old API controls inactive during a switch');
          await decisionTab('#s1-test-btn');
          await decisionTab('#s1-save-api-btn');
          await decisionTab('[data-s1-dialect]');
          window.holdDecision = false;
          await release('decisionWrite',{selected_envelope:'local',system1_mode:'local'});
          check(by('status-label').textContent==='Local', 'local decision mode clears API indicator');
          check(window.decisionSaves===3 && !window.decisionProbes && by('s1-local-path-input'),
            'the old form cannot re-enable or probe a decision API');
          check(window.selections.length===numChoices && window.decisionSaves===3,
            'decision tabs never change the main model');
          window.holdSelection = true;
          await pickRoute('remote');
          await pickRoute('local');
          check(window.selections.length===numChoices+1 && window.selections.at(-1)==='remote',
            'second route waits for the first');
          await release('modelSelection',{selected_envelope:'remote'});
          catalogs();
          check(window.modelSelection && window.selections.at(-1)==='local','last click wins even if the old selection was local');
          send('Only after local is saved');
          check(!window.commandRequest && by('composer-input').value==='Only after local is saved','no dispatch between saves');
          await release('modelSelection',{selected_envelope:'local'});
          catalogs('local');
          window.holdSelection = false;
          by('composer-input').value='';
          // A key from another setting is managed at its source. A failed
          // destination change needs a deliberate new selection before Run.
          window.holdDecision = true;
          for (const [hint,badge,detail,removable] of [
              ['Shared OpenAI (fixture)','Shared','OpenAI (fixture)',false],
              ['From SLIPSTREAM_DECISION_API_KEY','Environment','SLIPSTREAM_DECISION_API_KEY',false],
              ['fixture','✓ Saved','fixture',true]]) {
            await decisionTab('[data-s1-mode="api"]');
            await release('decisionWrite',{selected_envelope:'local',system1_mode:'api',system1_key_hint:hint});
            check(by('decision-model-card').querySelector('.saved-badge').textContent===badge &&
              by('decision-model-card').querySelector('.saved-key-mask').textContent===detail &&
              !!by('s1-clear-key-btn')===removable && !!by('s1-replace-key-btn'),
              'decision key source and allowed controls agree');
          }
          // Probe with the current receipt and no extra settings request.
          const savedRevision = window.settingsTag, writes = window.decisionSaves;
          await decisionTab('#s1-test-btn');
          check(!window.decisionWrite && window.decisionSaves===writes && window.decisionProbes===1 &&
                window.lastDecisionTest.settings_revision===savedRevision &&
                Object.keys(window.lastDecisionTest).length===1 &&
                by('decision-model-card').textContent.includes('Decision connected'),
                'probe unchanged Decision API without rewriting settings');
          const fillDecision = (id,value) => {
            by(id).value=value;
            by(id).dispatchEvent(new Event('input',{bubbles:true}));
          };
          const keyGroup = decision.querySelector('.saved-key-row');
          check(keyGroup.getAttribute('role')==='group' &&
            keyGroup.getAttribute('aria-labelledby').split(' ').map(id=>by(id).textContent).join(' ')==='Decision API key ✓ Saved' &&
            decision.querySelector('[role="status"]').textContent.includes('Decision connected'),
            'key source and test status are named');
          window.holdDecisionTest = true;
          await decisionTab('#s1-test-btn');
          check(!!window.pendingDecisionTest,'unchanged test awaits a provider');
          fillDecision('s1-api-model-input','edited-model');
          await release('pendingDecisionTest',{ok:true,message:'Late decision reply'});
          window.holdDecisionTest = false;
          check(!decision.querySelector('.conn-test-result') && by('s1-api-model-input').value==='edited-model' &&
                by('s1-test-btn').textContent==='Save and test', 'stale status cannot describe or erase a draft');
          await decisionTab('[data-s1-dialect="systemone"]');
          check(!window.decisionWrite && selectedChoices('dialect').join()==='systemone' &&
            by('s1-api-model-input').value==='edited-model', 'protocol change respects a draft');
          await decisionTab('#s1-test-btn');
          check(window.decisionWrite && window.decisionProbes===2 && window.lastDecision.dialect==='systemone' &&
            window.lastDecision.model==='edited-model', 'changed model waits for an explicit save');
          await release('decisionWrite',{selected_envelope:'local',system1_mode:'api',
            system1_model:'edited-model',system1_dialect:'systemone'});
          check(window.decisionProbes===3 && window.lastDecisionTest.settings_revision===window.settingsTag &&
            window.settingsTag!==savedRevision, 'probe only with the new receipt');
          await decisionTab('#s1-replace-key-btn');
          fillDecision('s1-api-key-input','synthetic');
          await decisionTab('#s1-test-btn');
          check(window.decisionWrite && window.decisionProbes===3 &&
            window.lastDecision.api_key==='synthetic', 'a key alone requires a save before a probe');
          await release('decisionWrite',{selected_envelope:'local',system1_mode:'api',system1_key_hint:'example'});
          check(window.decisionProbes===4 && Object.keys(window.lastDecisionTest).length===1 &&
            window.lastDecisionTest.settings_revision===window.settingsTag, 'a probe carries only the updated receipt');
          const editedURL = 'https://next.example.invalid/v1';
          fillDecision('s1-api-url-input',editedURL);
          await decisionTab('[data-s1-dialect="decisions"]');
          await decisionTab('#s1-replace-key-btn');
          check(by('s1-api-url-input').value===editedURL && selectedChoices('dialect').join()==='decisions' &&
            !window.decisionWrite, 'opening the key editor keeps the intended endpoint and protocol');
          fillDecision('s1-api-key-input','cancelled-value');
          await decisionTab('#s1-cancel-key-btn');
          await decisionTab('#s1-replace-key-btn');
          check(by('s1-api-url-input').value===editedURL && !by('s1-api-key-input').value,
            'cancel discards only the replacement key');
          fillDecision('s1-api-key-input','test-replacement');
          await decisionTab('#s1-test-btn');
          check(window.decisionWrite && window.lastDecision.base_url===editedURL &&
            window.lastDecision.dialect==='decisions' && window.lastDecision.api_key==='test-replacement' &&
            window.decisionProbes===4, 'the replacement travels only with its intended destination');
          await release('decisionWrite',{error:'Refused test update'},false);
          check(window.decisionProbes===4 && by('status-label').textContent==='Check model',
            'failed key and endpoint change never starts a probe');
          await pickRoute('local');
          catalogs('local');
          const retained = window.settingsTag;
          await decisionTab('[data-s1-preset="Groq"]');
          check(window.lastDecision.settings_revision===retained && !('api_key' in window.lastDecision),
            'a preset never copies the saved key into a different service');
          await release('decisionWrite',{error:'Replace key or remove it. Choose your main model again.'},false);
          send('Keep this draft here');
          check(window.settingsTag===retained && !window.commandRequest && by('composer-input').value==='Keep this draft here' &&
            by('status-label').textContent==='Check model', 'refused preset leaves the draft blocked');
          fillDecision('s1-api-url-input',editedURL);
          fillDecision('s1-api-model-input','alternate');
          await decisionTab('[data-s1-dialect="decisions"]');
          window.deferPermission = true;
          by('open-screen-perm-btn').click();
          window.deferPermission = false;
          const editedField = by('s1-api-url-input');
          await release('latePermission',{screen_capture_granted:false,accessibility_granted:false});
          check(by('s1-api-url-input')===editedField && editedField.value===editedURL,
            'permission refresh preserves edited model controls');
          await decisionTab('#s1-clear-key-btn');
          check(window.decisionWrite && window.lastDecision.clear_key===true &&
            Object.keys(window.lastDecision).length===2 && window.lastDecision.settings_revision===retained,
            'remove sends only the saved credential operation and receipt');
          await release('decisionWrite',{selected_envelope:'local',system1_mode:'api',system1_key_hint:null});
          check(by('s1-api-url-input').value===editedURL && by('s1-api-model-input').value==='alternate' &&
            !by('s1-api-key-input').value && selectedChoices('dialect').join()==='decisions' &&
            by('s1-test-btn').textContent==='Save and test' && window.decisionProbes===4,
            'removing a key preserves unsaved settings and never tests the previous server');
          await decisionTab('[data-s1-mode="local"]');
          await release('decisionWrite',{selected_envelope:'local',system1_mode:'local',system1_key_hint:null});
          window.holdDecision = false;
          check(by('status-label').textContent==='Check model', 'decision changes alone cannot restore confirmation');
          catalogs();
          await pickRoute('local');
          catalogs('local');
          check(!window.commandRequest && by('status-label').textContent==='Local',
              'reselecting the model restores controls without submitting the draft');
          by('composer-input').value='';
          window.holdDiscovery = true;
          await pickRoute('remote');
          const oldScan = window.discoveryRequest;
          window.discoveryRequest = null;
          by('test-conn-btn-remote').click();
          by('server-url-input').value = 'https://example.invalid/v1';
          by('save-server-btn').click();
          check(by('test-conn-btn-remote').disabled && lastFor('remote').textContent==='Not tested','cannot test during save');
          by('server-url-input').value = 'https://next.example.invalid/v1';
          by('save-server-btn').click();
          await flush();
          check(window.remoteRequests===1,'overlapping saves are serialized');
          await release('remoteWrite',{status:{selected_envelope:'remote',remote_server_url:'https://example.invalid/v1'}});
          check(window.remoteRequests===2 && by('test-conn-btn-remote').disabled,'still saving');
          await release('remoteWrite',{status:{selected_envelope:'remote',remote_server_url:'https://next.example.invalid/v1'}});
          check(by('server-url-input').value==='https://next.example.invalid/v1' && !by('test-conn-btn-remote').disabled,'last save wins');
          await release('connectionRequest',{...probe,envelope:'remote',provider:'remote'});
          await release('discoveryRequest',{models:[]});
          oldScan.resolve(answer({models:[{id:'stale', label:'Obsolete model',live_verified:true}]}));
          window.holdDiscovery = false;
          await flush();
          check(!by('models-list').textContent.includes('Obsolete model') &&
            !document.querySelector('.conn-test-result') && lastFor('remote').textContent==='Not tested',
            'old test and catalog discarded when target changes');
          by('test-conn-btn-remote').click();
          await release('connectionRequest',{...probe,envelope:'remote',provider:'remote',endpoint:'https://example.invalid/v1'});
          check(lastFor('remote').textContent==='Test failed','old endpoint cannot validate new settings');
          catalogs('remote','remote');
          await pickRoute('cloud');
          catalogs('openai');
          window.holdSelection = true;
          document.querySelector('#models-list [data-prov="anthropic"]').click();
          await flush();
          check(window.lastSelection.provider==='anthropic' && !('model' in window.lastSelection),
            'provider tab leaves model selection to its saved preference');
          catalogs();
          await release('modelSelection',{selected_envelope:'cloud',active_provider:'anthropic',active_model:'test-claude'});
          catalogs('anthropic');
          check(by('cloud-model-picker-btn').textContent.includes('test-claude'), 'provider-specific model restored');
          window.holdSelection = false;
          document.querySelector('#models-list [data-prov="openai"]').click();
          await flush();
          catalogs('openai');
          by('test-conn-btn-cloud').click();
          await release('connectionRequest',{...probe,envelope:'cloud',provider:'openai'});
          check(lastFor('cloud').textContent.includes('43 ms'),'cloud test measured');
          await decisionTab('#s1-test-btn');
          check(window.decisionProbes===5 && !window.connectionRequest &&
            by('decision-model-card').textContent.includes('Decision connected'),
            'decision test never calls the main provider, even after redraws');
          by('clear-api-key-btn').click();
          await flush();
          await release('keyWrite',{selected_envelope:'cloud',saved_keys:{}});
          check(!by('decision-model-card').textContent.includes('Decision connected'),
            'key removal also invalidates shared decision credentials');
          check(!document.querySelector('.conn-test-result') && lastFor('cloud').textContent==='Not tested' &&
            last().textContent==='<1 ms<test-model>', 'key removal only clears its own result');
          window.holdDiscovery=true;
          await pickRoute('remote');
          catalogs('remote');
          by('test-conn-btn-remote').click();
          by('save-server-btn').click();
          window.holdSelection = true;
          await pickRoute('local');
          check(!window.modelSelection,'save queued before local selection');
          const conflict = {settings_changed:true,error:'Model settings changed.'};
          await release('discoveryRequest',conflict,false);
          check(!window.initialSettings,'superseded scan cannot drop a queued selection');
          window.holdDiscovery=false;
          await release('connectionRequest',conflict,false);
          check(!window.initialSettings,'superseded test cannot drop a queued selection');
          send('Draft for local only');
          check(!window.commandRequest && by('composer-input').value==='Draft for local only','draft preserved during save');
          await release('remoteWrite',{status:{selected_envelope:'remote'}});
          check(window.modelSelection && !window.commandRequest, 'no implicit dispatch after save');
          await release('modelSelection',{},false);
          catalogs();
          await decisionTab('[data-s1-mode="local"]');
          send('Still local only');
          check(!window.commandRequest && by('composer-input').value==='Still local only',
            'a successful decision save cannot unblock a failed main selection');
          window.holdSelection = false;
          await pickRoute('local');
          check(!window.commandRequest,'saving settings may never replay a draft');
          by('composer-input').value='';
          send('Send this local draft');
          check(!by('confirm-backdrop').classList.contains('hidden'),'approval before model change');
          await pickRoute('remote');
          by('confirm-approve').click();
          check(!window.commandRequest && by('composer-input').value==='Send this local draft',
               'a model change invalidates confirmation and restores the draft');
          await pickRoute('local');
          by('composer-input').value='';
          by('model-comparison').open = false;
          by('system-diagnostics').open = true;
          mode('bar');
          by('bar-target-btn').click();
          await flush();
          check(by('bar-target-btn').textContent==='Current window' &&
                by('mode-label').textContent==='In background', 'cycling targets never promotes Background');
          by('bar-target-btn').click();
          await flush();
          const barScope = by('bar-target-btn');
          const nextVisible = () => getComputedStyle(barScope,'::before').content.includes('Next');
          const plainScope = () => !nextVisible() && !barScope.hasAttribute('aria-label') &&
            barScope.title==='Cycle desktop scope · '+barScope.textContent;
          check(barScope.textContent==='Test panel' && plainScope(), 'only the selected app appears at rest');
          {
            const scope = by('bar-target-btn'), input = by('bar-input');
            const list = {apps:['Test panel']}, late = {apps:['Late panel']};
            const holdScope = () => {
              window.windowReplies = ['targetLookup'];
              scope.click();
              check(window.targetLookup && scope.getAttribute('aria-busy')==='true' &&
                    by('bar-run-btn').disabled && !reset.disabled, 'only Run waits for a target');
              check(by('bar-run-btn').textContent==='Wait' && by('bar-target-status').textContent==='Finding apps…' &&
                    by('bar-target-status').getAttribute('role')==='status', 'pending selection feedback');
            };
            const stillOnPanel = () => scope.textContent==='Test panel' && available() &&
              !scope.hasAttribute('aria-busy') && !window.commandRequest &&
              by('bar-run-btn').textContent==='Run' && !by('bar-target-status').textContent;
            input.value = 'Inspect selected panel';
            window.windowReplies = ['targetLookup'];
            scope.click();
            by('bar-form').dispatchEvent(new Event('submit',{bubbles:true,cancelable:true}));
            check(window.targetLookup && !window.commandRequest && input.value==='Inspect selected panel',
                  'keyboard submit keeps draft while changing targets');
            const rec = window.recognizer;
            document.dispatchEvent(new KeyboardEvent('keydown',{key:'d',metaKey:true,bubbles:true}));
            check(window.recognizer===rec && visible('compact-bar-shell'), 'no voice on pending target');
            send('Updated draft');
            send('Inspect selected panel');
            await release('targetLookup',list);
            check(stillOnPanel() && input.value==='Inspect selected panel', 'edit and undo invalidate late cycle');
            for (const [body, ok] of [[{apps:[]},true],[{apps:['Another panel']},true],[null,true],[{},true],[{apps:[null]},true],[list,false]]) {
              holdScope();
              await release('targetLookup',body,ok);
              check(stillOnPanel(), 'lookup failure never cycles through a cached list');
            }
            check(visible('bar-toast') && by('bar-toast-text').textContent.includes('Target unchanged'),
                  'failed selection tells the user the target stayed unchanged');
            holdScope();
            await release('targetLookup',list);
            check(scope.textContent==='Current window' && !visible('bar-toast') && !window.commandRequest &&
                  by('bar-run-btn').textContent==='Run' && !by('bar-target-status').textContent,
                  'successful retry clears only the target error');
            holdScope();
            await release('targetLookup',list);
            check(stillOnPanel(), 'two completed cycles visit both targets');
            window.captureWindowDeadline = true;
            for (const delayedBody of [false,true]) {
              holdScope();
              const signal = window.lookupSignal;
              const expire = window.windowDeadline;
              if (delayedBody) {
                window.targetLookup.resolve({ok:true, json:()=>hold('heldBody')});
                window.targetLookup = null;
                await flush();
              }
              check(expire && signal && !signal.aborted && !available(), 'active scope has a deadline');
              expire();
              check(stillOnPanel() && signal.aborted, 'timeout restores Run and keeps the target');
              if (delayedBody) {
                window.heldBody.resolve(list);
                window.heldBody = null;
                await flush();
              } else await release('targetLookup',list);
              check(stillOnPanel(), 'response after timeout cannot retarget');
            }
            holdScope();
            const obsoleteDeadline = window.windowDeadline;
            window.windowReplies = ['nextScope'];
            scope.click();
            obsoleteDeadline();
            check(!available() && !window.lookupSignal.aborted, 'superseded alarm leaves new request active');
            await release('nextScope',null);
            await release('targetLookup',list);
            check(stillOnPanel(), 'late success cannot overrule a failed new selection');
            window.captureWindowDeadline = false;
            holdScope();
            document.querySelector('[data-settings-mode="drive"]').click();
            document.querySelector('[data-settings-mode="background"]').click();
            await release('targetLookup',late);
            check(stillOnPanel(), 'mode round trip invalidates target change');
            holdScope();
            mode('full');
            window.windowReplies = ['delayedMenu'];
            by('target-btn').click();
            document.body.click();
            await release('delayedMenu',late);
            check(by('target-menu').classList.contains('hidden') &&
                  !by('target-menu').textContent.includes('Late panel'), 'closed picker stays closed');
            window.windowReplies = ['failedMenu'];
            by('target-btn').click();
            await release('failedMenu',null);
            check(by('target-menu').classList.contains('hidden'), 'picker omits stale list on failure');
            by('target-btn').click();
            await flush();
            by('target-menu').querySelector('[data-value="Current window"]').click();
            mode('bar');
            await release('targetLookup',late);
            check(scope.textContent==='Current window' && !by('target-menu').textContent.includes('Late panel'),
                  'explicit target survives a delayed bar reply');
            holdScope();
            window.windowReplies = ['latestLookup'];
            scope.click();
            await release('latestLookup',list);
            await release('targetLookup',late);
            check(stillOnPanel() && input.value==='Inspect selected panel' &&
                  !by('target-menu').textContent.includes('Late panel'), 'latest cycle alone applies without sending');
            holdScope();
            reset.click();
            await release('targetLookup',late);
            check(starting() && !window.commandRequest, 'a late target cannot unblock a new thread');
            await release('resetRequest',{ok:true});
            check(stillOnPanel(), 'new thread cancels pending target');
            holdScope();
            window.stopQueue = ['scopeStop'];
            by('test-stop-btn').click();
            check(window.scopeStop, 'Stop starts immediately during target refresh');
            await release('targetLookup',late);
            check(commandButtons(true), 'a late target cannot unblock Stop');
            await release('scopeStop',{stopped:true,release:{released:true,message:'Keys released'}});
            check(stillOnPanel() && input.value==='Inspect selected panel', 'Stop invalidates target, preserves draft');
            window.didStop=false;
          }
          send('Send this test draft');
          check(!window.commandRequest && !by('confirm-backdrop').classList.contains('hidden'), 'awaiting approval');
          document.querySelector('[data-settings-mode="drive"]').click();
          by('confirm-approve').click();
          check(!window.commandRequest, 'mode changed during confirmation');
          document.querySelector('[data-settings-mode="background"]').click();
          mode('bar');
          send('First');
          const priorTick = window.liveTick;
          window.startPoll();
          check(!window.sent.mission_id, 'no stale task ID on ordinary command');
          check(window.sent.settings_revision===window.settingsTag, 'ordinary command uses confirmed route');
          await release('commandRequest',{...reply(turns),executed_live:true,
            telemetry:{submit_to_first_action_ms:14.7892,first_action_dispatch_ms:0.485,
              injected_to_completed_ms:1.23,other:99.001}});
          check(!by('diag-table').hidden && diagnostic().includes('18 ms') &&
              diagnostic().includes('14.79 ms') && diagnostic().includes('1.23 ms') &&
              !diagnostic().includes('99.001') && by('diag-tbody').rows.length===4, 'live engine timings');
          check(!rows().length && message.textContent.includes('Private test reply'), 'hidden list');
          check(by('bar-toast-meta').textContent.includes('18 ms'), 'subsecond reply timing');
          check(message.textContent.includes('Actions: Clicked @e2'), 'applied action');
          mode('full');
          repeat();
          reset.click();
          await release('resetRequest',{ok:true});
          await release('restore',{turns});
          check(!diagnostic().trim() && by('diag-table').hidden, 'timings cleared with thread');
          mode('bar');
          check(!message.textContent && !by('bar-toast-meta').textContent && !action.onclick && !secondary.onclick,
                'previous answer cleared');
          mode('full');
          check(!rows().length && list.querySelector('.empty-state'), 'delayed initial load ignored');

          let nowMs = 10000;
          Object.defineProperty(performance,'now',{configurable:true, value:()=>nowMs});
          send('Second');
          await release('statusRequest',{active:true,detail:'Old result'});
          check(!window.repolled && by('live-run-detail').textContent !== 'Old result', 'stale poll ignored');
          check(commandButtons(true), 'command controls disabled while working');
          reset.click();
          check(!window.resetRequest, 'no clear during an in-flight reply');
          const elapsed = by('live-run-elapsed'), steps = by('live-run-steps');
          const initialStep = steps.firstElementChild, fullStop = by('live-run-stop-btn');
          fullStop.focus();
          nowMs += 500;
          priorTick();
          check(elapsed.textContent==='0.0s', 'queued tick belongs to its original command');
          window.liveTick();
          check(elapsed.textContent==='0.5s' && initialStep && steps.firstElementChild===initialStep &&
                document.activeElement===fullStop, 'full clock keeps steps and Stop focus');

          mode('bar');
          check(action.onclick && action.textContent==='Stop', 'live Stop');
          const toast = by('bar-toast'), meta = by('bar-toast-meta');
          let heightReads = 0;
          Object.defineProperty(toast,'scrollHeight',{configurable:true, get() {
            heightReads++;
            return Reflect.get(Object.getPrototypeOf(this),'scrollHeight',this);
          }});
          action.focus();
          // A real view change renders the bar. Compare identities after that change.
          const barStep = steps.firstElementChild;
          const stopHandler = action.onclick, caption = action.firstChild, bodyText = message.firstChild;
          nowMs += 500;
          window.liveTick();
          document.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));
          check(action.onclick===stopHandler && action.firstChild===caption && message.firstChild===bodyText &&
                document.activeElement===action && barStep && steps.firstElementChild===barStep &&
                meta.textContent===window.sent.target+' · 1.0s' && !heightReads,
                'bar clock keeps Stop, focus and layout, and one Escape keeps Stop reachable');
          window.startPoll();
          const progress = {active:true,run_id:23,progress_id:window.sent.progress_id,
            prompt:window.sent.prompt,target:window.sent.target,mode:window.sent.mode,
            phase:'Checking',detail:'A fresh phase',
            steps:[{phase:'Checking',detail:'First step',elapsed_ms:400}]};
          for (const foreign of [
            {prompt:'Another question'},
            {target:'A different app'},
            {mode:'drive'},
            {progress_id:'00000000-0000-4000-8000-000000000000'},
            {progress_id:null},
            {run_id:0}
          ]) {
            await release('statusRequest',{...progress,...foreign,detail:'Another request'});
            check(!message.textContent.includes('Another request') && action.onclick===stopHandler &&
                  !heightReads, 'foreign command cannot replace progress or Stop');
            window.nextPoll();
          }
          check(typeof window.sent.progress_id==='string' && window.sent.progress_id.length===36,
                'command includes a progress identifier');
          await release('statusRequest',progress);
          check(message.textContent===progress.detail && by('bar-toast-heading').textContent===progress.phase &&
                steps.textContent.includes('First step') && heightReads>0, 'real phase updates layout');
          const phaseStep = steps.firstElementChild, phaseStop = action.onclick;
          check(plainScope() && barScope.textContent===window.sent.target, 'same scope needs no next cue');
          barScope.click();
          await flush();
          const nextLabel = 'Next · Current window. Running on Test panel. Change next target.';
          check(window.sent.target==='Test panel' && barScope.textContent==='Current window' &&
                by('target-label').textContent==='Current window' && nextVisible() &&
                barScope.title===nextLabel && barScope.getAttribute('aria-label')===nextLabel,
                'the next app is distinct from the submitted target');
          window.windowReplies = ['failedNextScope'];
          barScope.click();
          check(barScope.title.startsWith('Finding apps…') && nextVisible() && action.onclick===phaseStop,
                'a pending change preserves the next target and Stop');
          await release('failedNextScope',{apps:[]});
          check(nextVisible() && barScope.title===nextLabel && action.onclick===phaseStop,
                'failed lookup restores next target help without replacing Stop');
          action.focus();
          heightReads = 0;
          nowMs += 500;
          window.nextPoll();
          await release('statusRequest',{...progress,run_id:24,detail:'Same prompt, later request'});
          check(message.textContent===progress.detail && phaseStop===action.onclick && !heightReads,
                'progress stays attached to the first matching server run');
          window.nextPoll();
          await release('statusRequest',{...progress,elapsed_ms:1500});
          check(action.onclick===phaseStop && document.activeElement===action && steps.firstElementChild===phaseStep &&
                meta.textContent===window.sent.target+' · 1.5s' && !heightReads, 'clock-only poll keeps controls and layout');
          window.nextPoll();
          await release('statusRequest',{...progress,steps:[{...progress.steps[0],detail:'Updated step'}]});
          check(steps.textContent.includes('Updated step'), 'same-length step change renders');
          check(meta.textContent.startsWith(window.sent.target+' · '), 'phase keeps the submitted scope');
          barScope.click();
          await flush();
          check(plainScope() && barScope.textContent===window.sent.target, 'returning to the active app clears Next');
          barScope.click();
          await flush();
          check(nextVisible(), 'changing the next app again restores the cue');
          delete toast.scrollHeight;

          mode('pill');
          check(!action.onclick,'no stale Stop');
          nowMs += 500;
          window.liveTick();
          check(by('pill-status-text').textContent==='Stop · 2.0s' &&
                by('pill-mic-btn').getAttribute('aria-label')==='Stop and release input', 'pill clock keeps Stop');
          mode('full');
          check(elapsed.textContent==='2.0s', 'full view catches up on entry');
          mode('pill');
          await release('commandRequest',reply(turns));
          delete performance.now;
          mode('bar');
          check(plainScope() && barScope.textContent==='Current window', 'completion clears Next and keeps the selection');
          barScope.click();
          await flush();
          check(plainScope() && barScope.textContent==='Test panel', 'ordinary cycling stays unmarked');
          check(by('diag-tbody').rows.length===1 && !diagnostic().includes('14.79'), 'no stale action timings');
          check(message.textContent.includes('Private test reply') && action.textContent==='New thread' &&
            secondary.textContent==='Full view','finished reply replaces Stop when returning from pill');
          by('bar-toast-close').click();
          check(!action.onclick && !rows().length, 'no stale action on return');
          mode('full');
          repeat();
          check(available(), 'command controls enabled after response');
          const original = rows();
          // A browser without randomUUID cannot distinguish identical
          // submissions. It must still show elapsed time and offer Stop.
          Object.defineProperty(window.crypto,'randomUUID',{configurable:true,value:undefined});
          Object.defineProperty(performance,'now',{configurable:true,value:()=>nowMs});
          window.startPoll = null;
          send('Third');
          delete window.crypto.randomUUID;
          check(!('progress_id' in window.sent), 'legacy client can submit');
          if (window.startPoll) {
            window.startPoll();
            if (window.statusRequest) {
              await release('statusRequest',{active:true,run_id:25,prompt:window.sent.prompt,
                target:window.sent.target,mode:window.sent.mode,detail:'Identical foreign command'});
            }
          }
          nowMs += 500;
          window.liveTick();
          check(!window.startPoll && !window.statusRequest && elapsed.textContent==='0.5s' &&
                !by('live-run-detail').textContent.includes('Identical foreign command') &&
                !by('live-run-card').classList.contains('hidden') && !fullStop.disabled,
                'uncorrelated clients keep local time and Stop without shared progress');
          delete performance.now;
          const updated = turns.slice(2).concat([{role:'user',text:'new'},{role:'assistant',text:'updated',status:'error'}]);
          await release('commandRequest',reply(updated));
          repeat();
          check(rows().some(row=>original.includes(row)), 'unchanged messages reused');
          check(rows()[39].classList.contains('status-error') && rows()[39].textContent.includes('updated'), 'updated turn');
          check(!list.querySelector('reply') && list.textContent.includes('<reply>'),'escaped reply');
          list.querySelector('.thread-followup-btn').click();
          check(document.activeElement===by('composer-input'), 'Reply focuses input');
          mode('bar');
          check(!list.textContent, 'hidden transcript removed');
          mode('pill');
          mode('full');
          repeat();

          reset.click();
          check(starting(), 'visible pending thread reset');
          send('After reset');
          check(!window.commandRequest, 'no send during clear');
          const retired = window.recognizer;
          const delayedSpeech = retired.deliver;
          by('live-run-stop-btn').click();
          await flush();
          check(window.didStop && starting(), 'emergency stop cannot enable controls during clear');
          await release('resetRequest',{ok:true});
          check(available(), 'reset and Stop finished');
          check(!window.commandRequest, 'no queued command after stop');
          check(by('composer-input').value==='After reset', 'preserved draft');
          mode('pill');
          const finalResult = [{transcript:'Click Preview'}];
          finalResult.isFinal = true;
          delayedSpeech({resultIndex:0, results:[finalResult]});
          await flush();
          check(!window.commandRequest && by('composer-input').value==='After reset','late speech ignored');
          check(retired.aborted && retired !== window.recognizer, 'fresh recognizer');
          mode('full');
          by('run-btn').click();
          await release('commandRequest',{error:'Rejected fixture'},false);
          check(by('notice-text').textContent.includes('Rejected fixture'), 'error shown');
          for (const view of ['bar','full']) {
            mode(view);
            const denial = 'Screen Recording permission is required to see this window.';
            const before = window.permissionVisits?.length || 0;
            const open = view === 'bar' ? action : by('notice-action');
            send('Inspect sample');
            await release('commandRequest',{error:denial,needs_permission:'screen'},false);
            check((window.permissionVisits?.length || 0) === before && open.textContent === 'Open Screen Recording',
              'denial offers privacy settings without opening them ' + view);
            check((view === 'bar' ? message : by('notice-text')).textContent.includes(denial),
              'recording denial explanation ' + view);
            if (view === 'bar') {
              // Available card width in a 390 px browser with 16 px side gutters.
              const card = toast.closest('.compact-bar-card');
              card.style.width = '358px';
              const body = message.getBoundingClientRect(), button = open.getBoundingClientRect();
              check(message.clientWidth > 0 && message.scrollWidth <= message.clientWidth + 1 &&
                    message.scrollHeight <= message.clientHeight + 1 && body.bottom <= button.top &&
                    button.right <= card.getBoundingClientRect().right && visible('bar-toast-close'),
                    'full denial and recovery actions fit the narrow bar');
              card.style.removeProperty('width');
            }
            open.click();
            check(window.permissionVisits?.length === before + 1 && window.permissionVisits.at(-1) === 'screen',
              'deliberate open targets screen privacy ' + view);
            if (view === 'bar') {
              by('bar-toast-close').click();
              check(!visible('bar-toast') && !open.onclick && window.permissionVisits.length === before + 1,
                    'close clears the bar message without opening settings again');
            }
            send('Inspect again');
            await release('commandRequest',{error:'Slipstream could not capture the window. No click was sent.'},false);
            check(open.textContent !== 'Open Screen Recording', 'absent image requires no permission guess ' + view);
          }
          reset.click();
          await release('resetRequest',{ok:true});
          check(!by('notice-text').textContent, 'error removed');
          mode('bar');
          send('Offline');
          await release('commandRequest',null);
          check(message.textContent.includes('connected'), 'offline error');
          const skipReason = 'Skipped OS release delivery for 1 exited or PID-reused bound process(es); cleared local held state.';
          const skipped = 'Stopped. The target app closed or changed. Check for held keys or mouse buttons before continuing.';
          window.stopReceipt = {stopped:true,mission:null,release:{message:skipReason}};
          for (const view of ['bar', 'full']) {
            mode(view);
            reset.click();
            by('live-run-stop-btn').click();
            await flush();
            const notice = view==='bar' ? message : by('notice-text');
            check(notice.textContent===skipped, 'Stop warning in ' + view);
            await release('resetRequest', null);
            check(available() && notice.textContent.includes(skipped), 'late reset failure after Stop in ' + view);
          }
          window.stopReceipt = null;
          check(rows().length, 'conversation survives a failed reset after Stop');
          mode('full');
          reset.click();
          await release('resetRequest',{ok:false},false);
          check(available(), 'controls restored on reset failure');
          check(rows().length && by('notice-text').textContent.includes('Could not start'), 'failed clear retains thread');
          by('notice-action').click();
          await release('resetRequest',{ok:true});
          check(!rows().length,'retry clears thread');

          for (const [status,summary] of [
            ['stopped','Stopped: Test control changed'],
            ['confirmation','Confirmation required: Test selection'],
            ['preview','Preview — Test selection']
          ]) {
            mode('bar');
            send('Check selection');
            const plan = ['click @e2','press return'];
            const data = {summary,executed_live:false,plan_status:status,dsl_plan:plan,elapsed_ms:18};
            // Check a server transcript and a reply without a transcript.
            if (status==='stopped') data.thread = [{role:'assistant',text:summary,actions:plan,status}];
            await release('commandRequest',data);
            check(message.textContent.includes('Plan · Click @e2 · Press return'), 'bar shows plan ' + status);
            mode('full');
            const row = rows().at(-1);
            check(row.classList.contains('status-'+status) && row.querySelector('.thread-actions-row').textContent.includes('Plan') &&
                Array.from(row.querySelectorAll('.thread-action-chip'), c=>c.textContent).join('|')==='Click @e2|Press return',
                'history shows plan ' + status);
          }
          for (const serverThread of [true, false]) {
            mode('bar');
            send('Paste');
            const summary = 'Paste unverified. Check the destination.';
            const actions = ['paste_tsv "fixture-only"'];
            const data = {summary,executed_live:true,plan_status:'unverified',dsl_plan:actions};
            if (serverThread) data.thread = [{role:'assistant',text:summary,actions,status:'unverified'}];
            await release('commandRequest', data);
            check(message.textContent===summary, 'no paste contents or confirmation in the bar');
            mode('full');
            const row = rows().at(-1);
            check(row.classList.contains('status-unverified') && row.textContent.includes(summary) &&
              !row.querySelector('.thread-action-chip') && !row.textContent.includes('fixture-only'),
              'unverified paste is not a confirmed action');
          }
          send('Check permission');
          await release('commandRequest',{summary:'Permission required',needs_permission:'accessibility',
             executed_live:false,dsl_plan:['click @e2']});
          const permission = rows().at(-1);
          check(permission.classList.contains('status-permission') &&
              permission.querySelector('.thread-action-chip').textContent==='Click @e2', 'permission is a plan');
          send('Describe the document in Reader');
          await release('commandRequest',{summary:'Screen access required',needs_permission:'screen',
              executed_live:true,dsl_plan:['open_app "Reader"']});
          const switched = rows().at(-1);
          check(switched.classList.contains('status-permission-after-action') &&
              switched.querySelector('.thread-action-chip').textContent==='Opened Reader' &&
              !switched.querySelector('.thread-actions-row').textContent.includes('Plan'),
              'permission after completed focus change');
          send('Describe selection');
          await release('commandRequest',{summary:'Stopped: an example',executed_live:false,dsl_plan:[]});
          check(rows().at(-1).classList.contains('status-done'), 'informational answer has no plan status');
          reset.click();
          await release('resetRequest',{ok:true});

          mode('bar');
          send('Pending');
          by('live-run-stop-btn').click();
          await flush();
          await release('commandRequest',{...reply(turns),summary:'Late success'});
          check(!message.textContent.includes('Late success') && !diagnostic().trim() &&
                !by('bar-run-btn').disabled, 'stop invalidates late reply and timing');
          send('Start test');
          const task = {id:'fixture',status:'running',goal:'Test only'};
          await release('commandRequest',{...reply(turns),mission:task,timing_kind:'mission-started'});
          check(diagnostic().includes('Task start') && by('diag-tbody').rows.length===1, 'admission clock');
          check(action.textContent==='Pause' && secondary.textContent==='Stop', 'mission controls');
          {
            const input = by('bar-input'), stop = secondary.onclick;
            input.value = 'New guidance';
            input.dispatchEvent(new Event('input',{bubbles:true}));
            check(visible('bar-toast') && secondary.onclick===stop && !!stop &&
              action.textContent==='Pause', 'typing preserves the active task controls');
            send('Credential fixture marker');
            check(!window.commandRequest && message.textContent.includes('directly') &&
              !message.textContent.includes('marker') && secondary.onclick===stop,
              'a rejected draft keeps the task Stop reachable');
          }
          action.click();
          await release('controlRequest',{error:'Pause refused'},false);
          check(message.textContent.includes('Pause refused') && action.textContent==='Pause' &&
            secondary.textContent==='Stop' && secondary.onclick, 'a failed pause keeps Stop available');
          send('Guidance');
          check(window.sent.mission_id==='fixture', 'guidance carries the current task ID');
          await release('commandRequest',{...reply(turns),mission:task,timing_kind:'mission-resumed'});
          check(diagnostic().includes('Task resume'), 'guidance clock');
          mode('full');
          reset.click();
          await release('resetRequest',{ok:true});
          mode('bar');
          check(action.textContent==='Pause' && secondary.textContent==='Stop' && secondary.onclick, 'mission survived clear');
          action.click();
          check(window.control.action==='pause', 'bar pause');
          await release('controlRequest',{mission:{...task,status:'paused'}});
          check(action.textContent==='Resume' && by('bar-toast-heading').textContent==='Task paused',
            'paused task without a named milestone');
          action.click();
          check(window.control.action==='resume' && window.control.mission_id===task.id, 'resume identifies the displayed task');
          check(window.control.settings_revision===window.settingsTag,'resume uses confirmed route');
          window.didStop=false;
          secondary.click();
          await flush();
          check(window.didStop,'bar task stop must release input');
          await release('controlRequest',{mission:task});
          check(by('mission-card').classList.contains('hidden') && action.textContent!=='Pause', 'late resume after bar stop');
          {
            // Place this pair beyond the previous synthetic Escape interval.
            let stamp = 50000;
            Object.defineProperty(performance,'now',{configurable:true, value:()=>stamp});
            const escapeKey = (repeat=false) => document.dispatchEvent(
              new KeyboardEvent('keydown',{key:'Escape',repeat,bubbles:true}));
            send('Keyboard task');
            await release('commandRequest',{...reply([]),mission:task,timing_kind:'mission-started'});
            const stop = secondary.onclick, before = window.stopCount;
            escapeKey();
            escapeKey(true);
            check(window.stopCount===before && visible('bar-toast') && !!stop && secondary.onclick===stop,
              'one Escape and its repeat keep task Stop available');
            stamp += 250;
            escapeKey();
            await flush();
            check(window.stopCount===before+1 && !visible('mission-card') && !secondary.onclick &&
              visible('bar-toast'), 'two Escape presses stop the task once');
            stamp += 1500;
            escapeKey();
            check(!visible('bar-toast') && window.stopCount===before+1, 'Escape can dismiss a finished notice');
            delete performance.now;
          }
          mode('full');
          const selectTarget = async target => {
            by('target-btn').click();
            await flush();
            by('target-menu').querySelector('[data-value="'+target+'"]').click();
            check(by('target-label').textContent===target, 'fixture target changed');
          };
          window.fixtureApps = ['Test panel','Notes'];
          document.querySelector('[data-settings-mode="drive"]').click();
          await selectTarget('Whole screen');
          check(by('target-menu').querySelector('[data-value="Notes"]'), 'Notes available to the scope picker');
          const expectApproval = (prompt, heading, label) => {
            send(prompt);
            const dialog = by('confirm-backdrop');
            check(!window.commandRequest && !dialog.classList.contains('hidden') &&
              by('confirm-destination').textContent==='Whole screen · This Mac', 'confirmation shows submitted scope');
            check(dialog.getAttribute('role')==='alertdialog' && dialog.getAttribute('aria-labelledby')==='confirm-heading' &&
              document.activeElement===by('confirm-cancel') && by('confirm-approve').classList.contains('danger-btn'),
              'confirmation keeps its accessible warning and focuses Cancel');
            check(by('confirm-heading').textContent===heading && by('confirm-approve').textContent===label,
              'confirmation wording for '+prompt);
            if (label==='Continue') check(by('confirm-subject').textContent===prompt, 'quoted instruction kept intact');
          };
          for (const [prompt, heading, label] of [
            ['Write “Delete a reminder in Notes”', 'Review sensitive text', 'Continue'],
            ["Type 'Pay today'", 'Review sensitive text', 'Continue'],
            ['Type ‘Send this’', 'Review sensitive text', 'Continue'],
            ['Send a reminder in Notes', 'Send message', 'Send'],
            ['Type "Hello" then send "Goodbye"', 'Send message', 'Send'],
            ['Type "Send this', 'Send message', 'Send'],
            ['Delete a file', 'Delete file', 'Delete file'],
            ['Pay invoice', 'Confirm payment', 'Confirm payment']
          ]) {
            expectApproval(prompt, heading, label);
            by('confirm-cancel').click();
            check(!window.commandRequest && by('confirm-backdrop').classList.contains('hidden'), 'Cancel sends nothing');
          }
          const confirmWholeScreen = missionId => {
            const prompt = 'Type "Send a reminder in Notes"';
            expectApproval(prompt, 'Review sensitive text', 'Continue');
            by('confirm-approve').click();
            check(window.commandRequest && window.sent.prompt===prompt && window.sent.mode==='drive' &&
              window.sent.target==='Whole screen' && window.sent.mission_id===missionId,
              'quoted app label cannot retarget '+(missionId ? 'guidance' : 'a command'));
          };
          confirmWholeScreen();
          await release('commandRequest',{summary:'Fixture reply'});
          send('Second test');
          check(window.sent.target==='Whole screen' && !window.sent.mission_id, 'whole screen task start');
          await release('commandRequest',{...reply(turns),mission:task,timing_kind:'mission-started'});
          confirmWholeScreen(task.id);
          window.didStop=false;
          by('mission-stop-btn').click();
          await flush();
          check(window.didStop,'task card stop must release input');
          await release('commandRequest',{...reply(turns),mission:task,timing_kind:'mission-resumed'});
          check(by('mission-card').classList.contains('hidden') && !diagnostic().trim() &&
                !by('run-btn').disabled, 'late guidance after card stop');
          window.fixtureApps = null;
          await selectTarget('Test panel');
          document.querySelector('[data-settings-mode="background"]').click();
          mode('bar');
          send('Third test');
          await release('commandRequest',{...reply(turns),mission:task,timing_kind:'mission-started'});
          window.holdTaskStatus=true;
          const warning='Skipped OS release delivery for 2 exited or PID-reused bound process(es); cleared local held state.';
          window.stopReceipt={stopped:true,mission:{...task,status:'stopped'},release:{released:true,message:warning},
            message:'Stopped active task. '+warning};
          secondary.click();
          await flush();
          check(message.textContent.includes(skipped) && action.textContent!=='Pause' &&
                by('mission-stop-btn').textContent==='Dismiss', 'show stopped task and warning without waiting for status');
          check(!window.taskStatus,'no redundant status request after a complete stop receipt');
          for (const unverified of [true, false]) {
            send('Check a sheet');
            const result = {id:'sheet', status:'completed', paste_unverified:unverified,
              final_report:unverified ? 'Paste unverified. Check the destination.' : 'Rows verified.'};
            await release('commandRequest',{...reply(turns),mission:result,timing_kind:'mission-started'});
            check(by('mission-milestone').textContent===(unverified?'Paste unverified':'Task finished') &&
                message.textContent.includes(result.final_report) && by('mission-stop-btn').textContent==='Dismiss',
                'terminal paste report and controls');
          }
          by('mission-stop-btn').click();
          check(!visible('bar-toast') && !visible('mission-card'), 'explicit dismissal retires a completed task');
          // Each attempt owns exactly one utterance. Use synthetic callbacks only.
          mode('full');
          window.holdTaskStatus = false;
          window.recognizer?.finish();
          const voice = by('voice-btn'), composer = by('composer-input'), pill = by('pill-mic-btn');
          const listening = () => voice.getAttribute('aria-pressed') === 'true';
          const startVoice = () => {
            const before = window.recognizer;
            voice.click();
            const rec = window.recognizer;
            check(rec instanceof SpeechStub && rec !== before, 'fresh speech attempt');
            return rec;
          };
          const part = (transcript, isFinal = true) => Object.assign([{transcript}], {isFinal});
          const spoken = {resultIndex:0, results:[part('Click Preview')]};
          const idle = () => !listening() && !by('voice-label').textContent.includes('Listening');
          window.failVoiceStart = true;
          startVoice();
          window.failVoiceStart = false;
          check(idle() && !window.commandRequest, 'failed start cannot claim listening');
          window.deferVoiceStart = true;
          const failed = startVoice();
          check(!by('voice-label').textContent.includes('Listening'), 'waiting for speech start');
          window.deferVoiceStart = false;
          failed.onstart?.({});
          check(listening(), 'actual speech start');
          failed.onerror({error:'not-allowed'});
          check(idle(), 'recognition error clears listening');

          const firstVoice = startVoice();
          const initialCommands = window.commandCount;
          composer.value = 'Keep my draft';
          failed.deliver(spoken);
          failed.finish();
          firstVoice.deliver({resultIndex:0, results:[part('Click ',true),part('Pre',false)]});
          await flush();
          check(listening() && composer.value==='Keep my draft' && !window.commandRequest &&
                window.commandCount===initialCommands, 'interim and obsolete speech cannot submit or erase a draft');
          composer.value = '';
          firstVoice.deliver({resultIndex:1, results:[part('Click '),part('Preview')]});
          await flush();
          check(window.commandCount===initialCommands+1 && window.sent.prompt==='Click Preview' &&
                window.sent.target==='Test panel' && window.sent.mode==='background', 'complete utterance before end');
          await release('commandRequest',reply([]));
          firstVoice.deliver(spoken);
          firstVoice.finish();
          await flush();
          check(idle() && !window.commandRequest && window.commandCount===initialCommands+1,
                'duplicate final after completion ignored');

          const finishing = startVoice();
          voice.click();
          check(finishing.stopped, 'ordinary microphone stop requests a final');
          finishing.deliver(spoken);
          finishing.finish();
          await flush();
          check(window.commandCount===initialCommands+2 && window.sent.prompt==='Click Preview',
                'ordinary stop accepts one last complete command');
          await release('commandRequest',reply([]));

          const staleVoice = async (label, change) => {
            composer.value = '';
            const rec = startVoice(), count = window.commandCount;
            await change();
            composer.value = 'New draft';
            rec.deliver(spoken);
            rec.finish();
            await flush();
            check(window.commandCount===count && !window.commandRequest && composer.value==='New draft',
                  'old speech after '+label);
            composer.value = '';
          };
          await staleVoice('target change', () => selectTarget('Current window'));
          await selectTarget('Test panel');
          await staleVoice('mode change', () => {
            by('mode-menu').querySelector('[data-value="drive"]').click();
            check(by('mode-label').textContent==='Move cursor', 'fixture mode changed');
          });
          by('mode-menu').querySelector('[data-value="background"]').click();
          await staleVoice('model change', async () => {
            await pickRoute('remote');
            check(window.savedEnvelope==='remote', 'fixture model changed');
          });
          await pickRoute('local');
          await staleVoice('completed thread reset', async () => {
            reset.click();
            await release('resetRequest',{ok:true});
          });

          mode('pill');
          const ended = window.recognizer;
          check(listening(), 'voice pill available');
          ended.finish();
          await flush();
          check(idle() && !pill.textContent.includes('Listening'), 'one-shot pill returns to idle');
          mode('full');
          send('Check the status');
          const starts = window.voiceStarts, stops = window.stopCount;
          check(window.commandRequest, 'command active before pill stop');
          mode('pill');
          check(window.voiceStarts===starts && /stop/i.test(pill.textContent+' '+(pill.getAttribute('aria-label')||'')),
                'busy pill offers Stop without opening the microphone');
          window.stopReceipt = {stopped:true, mission:null, release:{released:true, message:warning}};
          pill.click();
          await flush();
          window.liveTick();
          check(window.stopCount===stops+1 && window.voiceStarts===starts, 'pill stops once without recording');
          await release('commandRequest',{...reply([]),summary:'Late voice success'});
          const shownMode = document.documentElement.dataset.windowMode;
          check((shownMode==='bar' && visible('bar-toast') && message.textContent.includes(skipped)) ||
                (shownMode==='full' && visible('notice-bar') && by('notice-text').textContent.includes(skipped)),
                'pill release warning survives the stale command response');
          const voiceShortcut = (repeat=false) => document.dispatchEvent(new KeyboardEvent('keydown',
            {key:'d',metaKey:true,repeat,bubbles:true,cancelable:true}));
          mode('full');
          document.querySelector('.nav-link[data-view="settings"]').click();
          voiceShortcut();
          check(listening() && !by('view-home').classList.contains('hidden'), 'visible voice from settings');
          voiceShortcut(true);
          check(listening(),'held shortcut never stops and restarts the microphone');
          window.recognizer.finish();
          mode('bar');
          voiceShortcut();
          check(listening() && document.documentElement.dataset.windowMode==='pill' &&
            pill.textContent.includes('Listening'),'visible voice from bar');
          for (const [body,ok,expected] of [
              [{summary:'Preview opened'},true,'Preview opened'],
              [{summary:'Screen access needed',needs_permission:'screen'},true,'Screen access needed'],
              [{error:'No route available'},false,'No route available']]) {
            window.recognizer.deliver(spoken);
            check(window.commandRequest && pill.textContent.includes('Stop'),'voice command can be stopped');
            await release('commandRequest',body,ok);
            check(document.documentElement.dataset.windowMode==='bar' && visible('bar-toast') &&
              message.textContent.includes(expected),'visible voice reply '+expected);
            if (ok) voiceShortcut();
          }
          mode('full');
          by('open-palette-btn').click();
          mode('pill');
          check(by('palette-backdrop').classList.contains('hidden') && listening(),'palette cannot cover voice');
          window.recognizer.finish();
          mode('full');
          send('Start a longer job');
          await release('commandRequest',{...reply(turns),mission:task,timing_kind:'mission-started'});
          const oldStarts=window.voiceStarts;
          mode('pill');
          voiceShortcut();
          check(window.voiceStarts===oldStarts && pill.textContent.includes('Stop'),
            'running task never hides a listening microphone');
          mode('full');
          by('mission-pause-btn').click();
          await release('controlRequest',{mission:{...task,status:'paused'}});
          window.stopQueue=['olderStop','newerStop'];
          by('mission-stop-btn').click();
          check(commandButtons(true), 'pending Stop disables commands');
          reset.click();
          check(!window.resetRequest, 'no reset during Stop');
          send('Leave this in the box');
          by('mission-pause-btn').click();
          voiceShortcut();
          check(window.olderStop && !window.commandRequest && !window.controlRequest &&
            window.voiceStarts===oldStarts && composer.value==='Leave this in the box',
            'pending Stop prevents Run, Resume and voice without losing a draft');
          by('test-stop-btn').click();
          const uncertain='Unable to verify durable OS release';
          await release('newerStop',{stopped:true,mission:null,release:{message:uncertain}});
          check(commandButtons(true), 'wait for both Stops');
          await release('olderStop',{stopped:true,mission:task,
            release:{message:'All held keys, modifiers, and mouse buttons were released.'}});
          check(available() && by('notice-text').textContent.includes(uncertain) && !window.commandRequest &&
              by('mission-card').classList.contains('hidden'), 'late Stop cannot hide a newer release warning');
          composer.value='';
          send('Check the current selection');
          check(!window.sent.mission_id, 'a late stop cannot resurrect a task');
          await release('commandRequest',reply(turns));
          check(rows().length>0,'populated speech failure setup');
          window.failVoiceStart=true;
          mode('pill');
          window.failVoiceStart=false;
          check(document.documentElement.dataset.windowMode==='bar' && !rows().length && idle(),
                'failed start clears hidden transcript and offers typing');
          mode('full');
          const plainRelease='All held keys, modifiers, and mouse buttons were released.';
          const cleanStop={stopped:true,mission:null,release:{message:plainRelease}};
          const skippedStop={stopped:true,mission:task,release:{message:skipReason}};
          const combined = 'Failed to allocate OS release event for 1 held input(s); hold retained for retry. '+warning;
          for (const detail of [combined, warning]) {
            window.stopReceipt={stopped:true,mission:null,release:{message:detail},message:'Stopped active task. '+combined};
            by('test-stop-btn').click();
            await flush();
            const notice=by('notice-text').textContent;
            check(notice.includes(combined) && notice.includes('Check for held keys or mouse buttons') &&
                  !notice.includes(plainRelease), 'keep combined release failures in the detail or summary');
          }
          window.stopQueue=['failedStop'];
          by('test-stop-btn').click();
          await release('failedStop',{stopped:false,release:{message:warning},
            message:warning+' Failed to persist stopped mission checkpoint.'},false);
          check(by('notice-text').textContent.startsWith('Stop unconfirmed.') &&
                by('notice-text').textContent.includes('Failed to persist stopped mission checkpoint.'),
                'a skipped release cannot turn a failed Stop into success');
          for (const view of ['bar','full']) {
            const notice=view==='bar' ? message : by('notice-text');
            const other=view==='bar' ? by('notice-text') : message;
            for (const olderFirst of [true,false]) {
              mode(view);
              const count=window.stopCount;
              reset.click();
              window.stopQueue=['olderStop','newerStop'];
              by('live-run-stop-btn').click();
              by('test-stop-btn').click();
              check(window.resetRequest && window.olderStop && window.newerStop &&
                    window.stopCount===count+2,'both Stops dispatch immediately in '+view);
              if (olderFirst) await release('olderStop',skippedStop);
              else await release('newerStop',cleanStop);
              check(commandButtons(true) && !notice.textContent.includes(plainRelease) &&
                    (!olderFirst || notice.textContent.includes(skipped)),
                    'do not claim release while a Stop is pending in '+view);
              if (olderFirst) await release('newerStop',cleanStop);
              else await release('olderStop',skippedStop);
              check(!visible('mission-card') && notice.textContent.includes(skipped) &&
                    !notice.textContent.includes(plainRelease) && visible(view==='bar'?'bar-toast':'notice-bar'),
                    'earlier warning survives both orders without reviving a task in '+view);
              await release('resetRequest',null);
              check(available() && notice.textContent.includes(skipped),'late reset preserves overlapping warning');
              mode(view==='bar'?'full':'bar');
              check(other.textContent.includes(skipped),'warning survives changing views');
              window.stopReceipt=cleanStop;
              by('test-stop-btn').click();
              await flush();
              check(other.textContent===plainRelease && window.stopCount===count+3,'separate retry can confirm');
              mode(view);
              check(notice.textContent===plainRelease,'no stale warning after a separate retry');
            }
          }
          mode('bar');
          window.stopQueue=['olderStop','newerStop'];
          by('test-stop-btn').click();
          by('test-stop-btn').click();
          await release('newerStop',{stopped:true,mission:{...task,id:'current',status:'paused',latest_action:plainRelease},
            release:{message:uncertain}});
          await release('olderStop',skippedStop);
          check(message.textContent.includes(uncertain) && message.textContent.includes(skipped) &&
                !message.textContent.includes(plainRelease) && action.textContent==='Resume' && secondary.textContent==='Stop',
                'preserve both warnings and the newest controls');
          mode('full');
          const latest = by('mission-latest').textContent;
          check(latest.includes(uncertain) && latest.includes(skipped) && !latest.includes(plainRelease),
                'the task card cannot contradict overlapping release warnings');
          mode('bar');
          action.click();
          check(window.control.action==='resume' && window.control.mission_id==='current',
                'late warning cannot retarget Resume');
          await release('controlRequest',{mission:{...task,id:'current'}});
          window.holdTaskStatus=true;
          window.stopReceipt={stopped:true,release:{message:plainRelease}};
          secondary.click();
          await flush();
          await release('taskStatus',{mission:null});
          window.holdTaskStatus=false;
          check(message.textContent===plainRelease && !visible('mission-card') && !action.onclick && !secondary.onclick,
                'bar retry retires the right task on a status poll');
          mode('full');
          for (const section of ['settings','models']) {
            document.querySelector('.nav-link[data-view="'+section+'"]').click();
            window.scrollTo(0,document.body.scrollHeight);
            window.stopReceipt={stopped:true,mission:null,release:{message:plainRelease},message:uncertain};
            by('test-stop-btn').click();
            await flush();
            const notice=by('notice-bar');
            const box=notice.getBoundingClientRect();
            check(!notice.closest('.hidden') && box.width>0 && box.top>=0 && box.bottom<=innerHeight &&
                  notice.textContent.includes(uncertain) && !notice.textContent.includes(plainRelease),
                  'release warning visible on '+section);
          }
          window.stopReceipt={stopped:true,mission:null,release:{message:plainRelease}};
          by('test-stop-btn').click();
          await flush();
          check(by('notice-text').textContent===plainRelease,'recognized release report');
          nav('home');
          send('Inspect local example');
          check(window.commandRequest && window.sent.settings_revision===window.settingsTag,'held execution before settings mismatch');
          window.holdSelection=true;
          nav('models');
          await pickRoute('remote');
          check(window.modelSelection && window.lastSelection.settings_revision===window.settingsTag,'delayed competing save');
          await release('commandRequest',{settings_changed:true,error:'Model settings changed.'},false);
          check(window.initialSettings && by('composer-input').value==='Inspect local example', 'stale send refreshes settings and restores the draft');
          await release('initialSettings',{selected_envelope:'subscription',codex_selected:true,codex_cli_available:true});
          const fresh = window.settingsTag;
          await release('modelSelection',{selected_envelope:'remote'});
          window.holdSelection=false;
          check(by('status-label').textContent==='Check model','old save cannot acknowledge a new destination');
          window.settingsTag=fresh;
          nav('home');
          send('Verify second example');
          check(!window.commandRequest && by('status-label').textContent==='Check model', 'refresh does not opt in to new selection');
          nav('models');
          await pickRoute('local');
          check(by('status-label').textContent.startsWith('Local') &&
                window.lastSelection.settings_revision===fresh, 'explicit reselect acknowledges current settings');
          mode('bar');
          const submittedScope = by('bar-target-btn').textContent;
          send('Inspect the bar draft');
          check(window.commandRequest && !by('bar-input').value, 'bar request in flight');
          window.windowReplies = ['pendingRestore'];
          by('bar-target-btn').click();
          check(by('bar-run-btn').textContent==='...' && by('bar-target-status').textContent==='Finding apps…',
                'target lookup does not replace active command state');
          await release('commandRequest',{settings_changed:true,error:'Model settings changed.'},false);
          check(window.initialSettings && by('bar-input').value==='Inspect the bar draft', 'stale bar reply restores the draft');
          await release('pendingRestore',{apps:['Test panel','Notes',submittedScope]});
          check(by('bar-target-btn').textContent===submittedScope && !window.commandRequest,
            'restored draft cannot be retargeted by pending lookup');
          mode('full');
          await release('initialSettings',{selected_envelope:'local'});
          nav('models');
          await pickRoute('local');
          nav('home');
          mode('bar');
          for (const change of ['app','mode','mission','finished','draft']) {
            if (change==='mission' || change==='finished') {
              window.captureMissionPoll = true;
              send('Start a scoped task');
              await release('commandRequest',{...reply([]),mission:task,timing_kind:'mission-started'});
            }
            send('Check the original scope');
            const input=by('bar-input'), submitted=window.sent;
            check(window.commandRequest && !input.value, 'issue the scoped command');
            if (change==='app') {
              barScope.click();
              await flush();
              check(barScope.textContent!==submitted.target && nextVisible(), 'picker changed before rejection');
            } else if (change==='mode') {
              document.querySelector('[data-settings-mode="drive"]').click();
              check(submitted.mode==='background', 'mode changed before rejection');
            } else if (change==='mission' || change==='finished') {
              check(submitted.mission_id===task.id, 'task selected before rejection');
              // A guidance command still owns the bar while mission status
              // updates the full task card, even through a terminal poll.
              const owner = action.onclick, guidance = message.textContent;
              window.holdTaskStatus = true;
              window.pollMission();
              await release('taskStatus',{mission:{...task,status:'paused'}});
              check(by('mission-pause-btn').textContent==='Resume' && !!owner &&
                action.onclick===owner && action.textContent==='Stop' && message.textContent===guidance,
                'background pause cannot replace a pending command Stop');
              window.captureMissionPoll = false;
              window.pollMission();
              await release('taskStatus',{mission:change==='mission'?null:{...task,status:'completed'}});
              window.holdTaskStatus = false;
              window.liveTick();
              check(visible('mission-card')===(change==='finished') &&
                visible('bar-toast') && action.onclick===owner && action.textContent==='Stop' &&
                message.textContent===guidance, 'command owns Stop after task ends or disappears');
            } else {
              input.value='Keep the new draft';
              input.dispatchEvent(new Event('input',{bubbles:true}));
            }
            await release('commandRequest',conflict,false);
            check(window.initialSettings && input.value===(change==='draft'?'Keep the new draft':'') &&
              message.textContent.includes('Model settings changed') && !window.commandRequest,
              'rejected draft cannot overwrite changed '+change);
            await release('initialSettings',{selected_envelope:'local'});
            await pickRoute('local');
          }
          mode('full');
          send('Send this scoped draft');
          check(visible('confirm-backdrop'), 'approval holds original scope');
          await pickRoute('remote');
          document.querySelector('[data-settings-mode="background"]').click();
          by('confirm-approve').click();
          check(!window.commandRequest && !composer.value && by('notice-text').textContent.includes('target changed'),
            'a model change cannot restore an approval after a scope change');
          await pickRoute('local');
          nav('models');
          window.noReceipt=true;
          await pickRoute('remote');
          check(by('status-label').textContent==='Check model','missing backend receipt fails closed');
          window.webkit.messageHandlers.check.postMessage('Conversation checks passed');
        })().catch(e=>window.webkit.messageHandlers.check.postMessage('Failed at '+e.message));
        true;
        """
        webView.evaluateJavaScript(scenarios) { _, error in
            if error != nil { exit(3) }
        }
    }

    func userContentController(_ c: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.frameInfo.isMainFrame, let result = message.body as? String else { exit(4) }
        print(result)
        fflush(stdout)
        exit(result == "Conversation checks passed" ? 0 : 5)
    }
}

MainActor.assumeIsolated {
    let app = NSApplication.shared
    app.setActivationPolicy(.prohibited)
    let check = ConversationCheck()
    let root = CommandLine.arguments.dropFirst().first ?? "apps/slipstream-desktop/public"
    do {
        try check.run(URL(fileURLWithPath: root, isDirectory: true))
    } catch {
        print("Cannot load the local app assets")
        exit(1)
    }
    Timer.scheduledTimer(withTimeInterval: 15, repeats: false) { _ in exit(6) }
    app.run()
}
