'use strict';

// Apply a session or terminal wire collection delta to its prior rows.
globalThis.SessionDockListRows = (() => {
  const cachedRowKeys = new WeakMap();
  function rowKey(row, key) {
    const nodeId = row.node_id || '';
    if (key === 'sid') {
      const source = row.source, sid = row.sid, record = row.record ?? null;
      const hit = cachedRowKeys.get(row);
      if (hit && hit.key === 'sid' && hit.nodeId === nodeId
          && hit.source === source && hit.sid === sid && hit.record === record) {
        return hit.id;
      }
      const id = `${nodeId}\n${JSON.stringify([source, sid, record])}`;
      cachedRowKeys.set(row, {key: 'sid', nodeId, source, sid, record, id});
      return id;
    }
    const val = row[key];
    const hit = cachedRowKeys.get(row);
    if (hit && hit.key === key && hit.nodeId === nodeId && Object.is(hit.val, val)) {
      return hit.id;
    }
    const id = `${nodeId}\n${val}`;
    cachedRowKeys.set(row, {key, nodeId, val, id});
    return id;
  }

  function expandRows(baseline, patch) {
    if (!patch.remove.length && !patch.upsert.length && !patch.order) return baseline.slice();
    const removed = patch.remove.length ? new Set(patch.remove) : null;
    const neededOld = new Set();
    const replaced = new Set();
    for (const item of patch.upsert) {
      replaced.add(item.id ?? rowKey(item.row, patch.key));
      if (item.id !== undefined) neededOld.add(item.id);
    }
    const old = neededOld.size ? new Map() : null;
    const filtered = [];
    for (let i = 0; i < baseline.length; i++) {
      const row = baseline[i];
      const id = rowKey(row, patch.key);
      if (old && neededOld.has(id)) old.set(id, row);
      if ((!removed || !removed.has(id)) && !replaced.has(id)) filtered.push(row);
    }
    let rows = filtered;
    const upserts = patch.upsert;
    if (upserts.length) {
      const built = new Array(upserts.length);
      let monotonic = true, prevIndex = -1;
      for (let k = 0; k < upserts.length; k++) {
        const item = upserts[k];
        if (!Number.isInteger(item.index) || item.index < 0 || item.index > filtered.length + k) {
          throw new Error('列表增量顺序无效');
        }
        if (item.index <= prevIndex) monotonic = false;
        prevIndex = item.index;
        let row = item.row;
        if (item.id !== undefined) {
          if (!old || !old.has(item.id)) throw new Error('列表增量缺少条目');
          row = {...old.get(item.id), ...item.set};
          for (const field of item.unset) delete row[field];
          if (item.agents) row.agent_items = expandRows(row.agent_items, item.agents);
        }
        built[k] = row;
      }
      if (monotonic) {
        const merged = new Array(filtered.length + upserts.length);
        let src = 0, u = 0;
        for (let dst = 0; dst < merged.length; dst++) {
          if (u < upserts.length && upserts[u].index === dst) merged[dst] = built[u++];
          else merged[dst] = filtered[src++];
        }
        rows = merged;
      } else {
        for (let k = 0; k < upserts.length; k++) rows.splice(upserts[k].index, 0, built[k]);
      }
    }
    if (patch.order) {
      const byId = new Map(rows.map(row => [rowKey(row, patch.key), row]));
      rows = patch.order.map(id => {
        if (!byId.has(id)) throw new Error('列表增量缺少条目');
        const row = byId.get(id); byId.delete(id); return row;
      });
      if (byId.size) throw new Error('列表增量顺序不完整');
    }
    return rows;
  }

  return Object.freeze({expandRows});
})();
