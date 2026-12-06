'use strict';

// Transport snapshots are separate from UI rows: rendering annotates/mutates
// those rows, while a delta must always apply to its original wire baseline.
globalThis.SessionDockNetwork = (() => {
  const nativeFetch = globalThis.fetch.bind(globalThis);
  const base = new URL('.', location.href);
  const api = new URL('api/', base).pathname;
  const snapshots = new Map();
  const expandedSnapshots = new Map();
  const maxExpandedSnapshots = 8;
  let stopped = '', sleeping = false, sequence = 0;
  let backgroundAbort = new AbortController();
  const pausedError = () => new DOMException('自动同步已暂停', 'AbortError');

  function pause(reason) {
    if (reason === 'idle') {
      if (sleeping) return;
      sleeping = true;
    } else {
      if (stopped === 'login' || stopped === reason) return;
      stopped = reason;
    }
    backgroundAbort.abort(pausedError());
    dispatchEvent(new CustomEvent('sessiondock-network-paused', {detail: reason}));
  }

  function resume() {
    if (!sleeping) return;
    sleeping = false;
    backgroundAbort = new AbortController();
    // Waking a page must never clear a stale-build or expired-login pause.
    if (!stopped) dispatchEvent(new Event('sessiondock-network-resumed'));
  }

  const isolateRow = row => row && typeof row === 'object'
    ? (Array.isArray(row.agent_items) ? {...row, agent_items: row.agent_items.map(item => ({...item}))} : {...row})
    : row;

  function isolateList(data) {
    if (!data || typeof data !== 'object') return data;
    const copy = {...data};
    for (const key of ['sessions', 'pending', 'sdk_sessions']) {
      if (Array.isArray(copy[key])) copy[key] = copy[key].map(isolateRow);
    }
    return copy;
  }

  function expand(wire, baseline) {
    const delta = wire.list_delta;
    if (!delta) return wire;
    if (!baseline || delta.base !== baseline.list_version) throw new Error('列表同步基线已失效');
    const result = {...wire};
    for (const [name, patch] of Object.entries(delta.collections)) {
      result[name] = wire.list_unchanged === true ? baseline[name] : SessionDockListRows.expandRows(baseline[name], patch);
    }
    delete result.list_delta;
    delete result.list_unchanged;
    return result;
  }

  async function request(input, init = {}, readList = false) {
    const url = new URL(input instanceof Request ? input.url : input, location.href);
    const internal = url.origin === base.origin && url.pathname.startsWith(api);
    if (!internal) return nativeFetch(input, init);
    const method = (init.method || (input instanceof Request ? input.method : 'GET')).toUpperCase();
    // Draft hydration/conflict reads belong to saving an editor. Automatic
    // draft-follow is paused by its caller, so saves can still rebase safely.
    const draftRead = method === 'GET' && url.pathname === api + 'session/conversation';
    const background = (method === 'GET' && !draftRead) || /\/api\/(audit\/browser|sessions\/unread|session\/conversation\/check)$/.test(url.pathname);
    // A stale page may still save editor drafts before reloading. An expired
    // login pauses writes too: repeatedly following the login redirect is waste.
    if (sleeping || (stopped && (background || stopped === 'login'))) throw pausedError();
    const signal = init.signal || (input instanceof Request ? input.signal : null);
    // Fetch resolves at the headers, while its body may still be streaming.
    // Native signal composition keeps cancellation alive for that whole body,
    // without retaining a listener for every request on the page's pause signal.
    const signals = [signal, background ? backgroundAbort.signal : null].filter(Boolean);
    const requestSignal = signals.length ? AbortSignal.any(signals) : undefined;
    const list = method === 'GET' && SessionDockCapabilities.config.list_delta
      && [api + 'sessions', api + 'term/list'].includes(url.pathname);
    const headers = new Headers(input instanceof Request ? input.headers : undefined);
    new Headers(init.headers).forEach((v, k) => headers.set(k, v));
    let cache, cacheKey, baseline, callerSig, run;
    if (list) {
      if (url.pathname === api + 'sessions') callerSig = url.searchParams.get('sig');
      url.searchParams.delete('sig');
      const key = new URL(url); key.searchParams.delete('force'); key.searchParams.sort();
      cache = key.searchParams.has('expanded') ? expandedSnapshots : snapshots;
      cacheKey = key.toString(); baseline = cache.get(cacheKey)?.data; run = ++sequence;
      headers.set('X-SessionDock-List', baseline?.list_version || 'new');
    }
    const response = await nativeFetch(list ? url : input, {...init, headers, signal:requestSignal});
    const destination = response.url ? new URL(response.url) : url;
    if (response.status === 401 || (response.redirected && destination.origin === base.origin
        && /\/__auth\//.test(destination.pathname))) {
      pause('login'); throw pausedError();
    }
    if (!list || !response.ok) {
      return readList ? {response, data: response.ok ? await response.json() : null} : response;
    }
    const wire = await response.json();
    requestSignal?.throwIfAborted();
    const data = expand(wire, baseline);
    if (data.list_version && (!cache.has(cacheKey) || cache.get(cacheKey).run < run)) {
      cache.delete(cacheKey);
      cache.set(cacheKey, {run, data});
      if (cache === expandedSnapshots && cache.size > maxExpandedSnapshots) {
        cache.delete(cache.keys().next().value);
      }
    }
    // An independent full read may have advanced the wire baseline while the
    // sidebar still holds an older signature.
    let output = data;
    if (wire.list_delta && wire.list_unchanged === true && callerSig && callerSig === data.sig) {
      const {sessions, ...envelope} = data;
      output = {...envelope, unchanged: true};
    }
    // Callers own the parsed rows. Keep the wire baseline isolated from cursor
    // and presentation updates, without encoding and decoding another body.
    if (readList) return {response, data: isolateList(output)};
    const resultHeaders = new Headers(response.headers);
    resultHeaders.delete('Content-Length'); resultHeaders.delete('Content-Encoding');
    return new Response(JSON.stringify(output), {status:response.status, statusText:response.statusText, headers:resultHeaders});
  }
  globalThis.fetch = (input, init) => request(input, init);
  const readList = (input, init) => request(input, init, true);
  return Object.freeze({pause, resume, readList, get paused() {return sleeping || !!stopped;},
    get reason() {return stopped || (sleeping ? 'idle' : '');}});
})();
