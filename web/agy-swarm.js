'use strict';

const AgySwarmBoard = {
  open(view) {
    if (view.agyBoard) return;
    view.closeToolbarMenus();
    const dialog = el('dialog', 'app-dialog agy-swarm-board');
    dialog.setAttribute('aria-labelledby', 'agy-swarm-heading');
    dialog.innerHTML = `
      <div class="modal-head agy-swarm-header">
        <div><h2 id="agy-swarm-heading">Swarm 看板</h2><p hidden></p></div>
        <button class="btn agy-swarm-members-toggle" type="button" aria-expanded="false" aria-controls="agy-swarm-roster" hidden>
          <span class="agy-swarm-members-label"></span><span class="agy-swarm-chevron" aria-hidden="true"></span>
        </button>
        <button class="modal-close" type="button" title="关闭" aria-label="关闭" autofocus>×</button>
      </div>
      <p class="agy-swarm-notice" role="status">正在读取看板…</p>
      <section class="agy-swarm-roster" id="agy-swarm-roster" aria-label="成员" tabindex="0" hidden><ul></ul></section>
      <section class="agy-swarm-feed" aria-labelledby="agy-swarm-posts" hidden>
        <h3 id="agy-swarm-posts">帖子</h3>
        <div class="agy-swarm-posts" tabindex="0"></div>
      </section>`;
    const board = {dialog, read: new AbortController(), data: null, timer: null};
    view.agyBoard = board;
    dialog.querySelector('.modal-close').onclick = () => this.close(view);
    const toggle = dialog.querySelector('.agy-swarm-members-toggle');
    const roster = dialog.querySelector('.agy-swarm-roster');
    const feed = dialog.querySelector('.agy-swarm-posts');
    toggle.onclick = () => {
      const atEnd = this.atEnd(feed);
      const opening = roster.hidden;
      roster.hidden = !opening;
      toggle.setAttribute('aria-expanded', String(opening));
      if (atEnd) feed.scrollTop = feed.scrollHeight;
    };
    dialog.addEventListener('close', () => {
      if (view.agyBoard === board) this.close(view);
    }, {once:true});
    document.body.append(dialog);
    dialog.showModal();
    const uid = view.uid;
    const refresh = async () => {
      if (view.agyBoard !== board) return;
      try {
        if (document.hidden) return;
        const {raw} = await view.request('api/native-sdk/swarm_board', {uid}, board.read.signal);
        if (view.agyBoard !== board) return;
        this.render(board, raw);
      } catch (error) {
        if (view.agyBoard !== board) return;
        this.notice(dialog, error.status === 404
          ? '此节点暂未提供 Swarm 看板。'
          : '无法更新看板，正在重试…');
      } finally {
        if (view.agyBoard === board) board.timer = setTimeout(refresh, 3000);
      }
    };
    void refresh();
  },

  close(view) {
    const board = view.agyBoard;
    if (!board) return;
    view.agyBoard = null;
    clearTimeout(board.timer);
    board.read.abort();
    board.dialog.close();
    board.dialog.remove();
  },

  notice(dialog, text) {
    const node = dialog.querySelector('.agy-swarm-notice');
    const hidden = !text;
    if (node.textContent !== text) node.textContent = text;
    if (node.hidden !== hidden) node.hidden = hidden;
  },

  sameMember(a, b) {
    return a?.name === b?.name && a?.role === b?.role
      && a?.phase === b?.phase && a?.model === b?.model && !!a?.killed === !!b?.killed;
  },

  sameMembers(a, b) {
    return Array.isArray(a) && Array.isArray(b)
      && a.length === b.length && a.every((member, index) => this.sameMember(member, b[index]));
  },

  samePost(a, b) {
    return a?.seq === b?.seq && a?.agent === b?.agent
      && a?.time === b?.time && a?.text === b?.text;
  },

  atEnd(feed) {
    return feed.scrollHeight - feed.clientHeight - feed.scrollTop <= 1;
  },

  render(board, raw) {
    const {dialog, data: previous} = board;
    const next = raw?.board;
    const title = dialog.querySelector('.agy-swarm-header p');
    const nextTitle = next?.title || '';
    const titleHidden = !nextTitle;
    if (title.textContent !== nextTitle) title.textContent = nextTitle;
    if (title.hidden !== titleHidden) title.hidden = titleHidden;
    const feedSection = dialog.querySelector('.agy-swarm-feed');
    const feedHidden = !next;
    if (feedSection.hidden !== feedHidden) feedSection.hidden = feedHidden;
    this.notice(dialog, next ? '' : raw?.unavailable === 'remote'
      ? '远程 Swarm 看板需在 Agy 中打开。' : '当前会话还没有 Swarm 看板。');
    board.data = next;
    const members = next?.members || [];
    const feed = dialog.querySelector('.agy-swarm-posts');
    if (!this.sameMembers(previous?.members || [], members)) {
      const atEnd = this.atEnd(feed);
      this.renderMembers(dialog, members);
      if (atEnd) feed.scrollTop = feed.scrollHeight;
    }
    if (!next) return;

    const oldPosts = previous?.posts || [];
    const nextPosts = next.posts || [];
    const appended = oldPosts.length <= nextPosts.length
      && (!oldPosts.length || (this.samePost(oldPosts[oldPosts.length - 1], nextPosts[oldPosts.length - 1])
        && oldPosts.every((post, index) => this.samePost(post, nextPosts[index]))));
    if (previous && appended && oldPosts.length === nextPosts.length) return;
    const follow = feed.scrollHeight - feed.clientHeight - feed.scrollTop < 24;
    if (!appended || !oldPosts.length) feed.replaceChildren();
    const slice = nextPosts.slice(appended ? oldPosts.length : 0);
    if (slice.length) {
      const fragment = document.createDocumentFragment();
      for (const post of slice) {
        const item = el('article', 'msg message-with-header agy-swarm-post');
        const header = el('div', 'message-header');
        if (post.agent) header.append(el('strong', '', '@' + post.agent));
        if (post.time) header.append(el('time', 'message-time', fmtTime(post.time)));
        const bubble = el('div', 'message-bubble');
        const message = el('div', 'mb');
        message.innerHTML = md(post.text, true);
        bubble.append(message);
        item.append(header, bubble);
        fragment.append(item);
      }
      feed.append(fragment);
    }
    if (!nextPosts.length) feed.append(el('p', 'agy-swarm-empty', '暂无帖子'));
    if (follow) feed.scrollTop = feed.scrollHeight;
  },

  renderMembers(dialog, members) {
    const toggle = dialog.querySelector('.agy-swarm-members-toggle');
    const roster = dialog.querySelector('.agy-swarm-roster');
    const label = toggle.querySelector('.agy-swarm-members-label');
    const text = `成员 · ${members.length}`;
    if (label.textContent !== text) label.textContent = text;
    toggle.hidden = !members.length;
    if (toggle.hidden) {
      roster.hidden = true;
      toggle.setAttribute('aria-expanded', 'false');
    }
    const states = {RUNNING:'运行中', WAITING:'等待中', STOPPED:'已停止',
      STARTING:'启动中', PARKED:'等待中', KILLED:'已结束'};
    const roles = {coordinator:'协调者', worker:'成员', verifier:'验证者',
      monitor:'监控员', narrator:'进度记录'};
    const rows = members.map(member => {
      const item = el('li', 'agy-swarm-member');
      const state = member.killed ? states.KILLED : states[member.phase] || member.phase;
      item.append(el('strong', '', '@' + member.name),
        el('span', 'agy-swarm-member-detail',
          [roles[member.role] || member.role, state].filter(Boolean).join(' · ')));
      if (member.model) item.append(el('span', 'agy-swarm-member-detail', member.model));
      return item;
    });
    roster.querySelector('ul').replaceChildren(...rows);
  },
};
