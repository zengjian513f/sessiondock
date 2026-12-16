'use strict';

globalThis.AgySwarmBoard = {
  open(view) {
    if (view.agyBoard) return;
    view.closeToolbarMenus();
    const dialog = el('dialog', 'app-dialog agy-swarm-board');
    dialog.setAttribute('aria-labelledby', 'agy-swarm-heading');
    dialog.setAttribute('aria-describedby', 'agy-swarm-topic');
    dialog.innerHTML = `
      <div class="modal-head agy-swarm-header">
        <div><h2 id="agy-swarm-heading">Swarm 看板</h2><p id="agy-swarm-topic" hidden></p></div>
        <select class="agy-swarm-select" aria-label="筛选成员" aria-controls="agy-swarm-post-list" hidden>
          <option value="">全部成员</option>
        </select>
        <button class="modal-close" type="button" title="关闭" aria-label="关闭" autofocus>×</button>
      </div>
      <p class="agy-swarm-notice" role="status">正在读取看板…</p>
      <div class="agy-swarm-columns" hidden>
        <section class="agy-swarm-roster" aria-labelledby="agy-swarm-members">
          <div class="agy-swarm-roster-head">
            <h3 id="agy-swarm-members">成员</h3>
            <button class="btn agy-swarm-all" type="button" aria-controls="agy-swarm-post-list" aria-pressed="true">全部成员</button>
          </div>
          <ul></ul>
        </section>
        <section class="agy-swarm-feed" aria-labelledby="agy-swarm-posts">
          <h3 id="agy-swarm-posts">帖子</h3>
          <div class="agy-swarm-posts" id="agy-swarm-post-list" tabindex="0"></div>
        </section>
      </div>`;
    const board = {dialog, read: new AbortController(), data: null, member: null, visiblePosts: null,
      renderedPosts: null, postNodes: null, timer: null};
    view.agyBoard = board;
    dialog.querySelector('.modal-close').onclick = () => this.close(view);
    dialog.querySelector('.agy-swarm-all').onclick = () => this.selectMember(board, null);
    const select = dialog.querySelector('.agy-swarm-select');
    select.onchange = () => this.selectMember(board, select.selectedIndex === 0 ? null : select.value);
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
    board.renderedPosts = null;
    board.postNodes = null;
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

  selectMember(board, name) {
    if (board.member === name) return;
    this.setMember(board, name);
    this.paintFilter(board);
    this.renderPosts(board);
  },

  setMember(board, name) {
    const columns = board.dialog.querySelector('.agy-swarm-columns');
    if (name === null) columns.style.removeProperty('flex-basis');
    else if (board.member === null) columns.style.flexBasis = `${columns.offsetHeight}px`;
    board.member = name;
    board.visiblePosts = null;
  },

  paintFilter({dialog, member}) {
    dialog.querySelector('.agy-swarm-all').setAttribute('aria-pressed', String(member === null));
    for (const button of dialog.querySelectorAll('.agy-swarm-member')) {
      button.setAttribute('aria-pressed', String(button.dataset.member === member));
    }
    const select = dialog.querySelector('.agy-swarm-select');
    select.selectedIndex = member === null ? 0 : Array.from(select.options)
      .findIndex((option, index) => index > 0 && option.value === member);
    dialog.querySelector('#agy-swarm-posts').textContent = member === null ? '帖子' : `帖子 · @${member}`;
  },

  render(board, raw) {
    const {dialog, data: previous} = board;
    const next = raw?.board;
    const title = dialog.querySelector('#agy-swarm-topic');
    const nextTitle = next?.title || '';
    const titleHidden = !nextTitle;
    if (title.textContent !== nextTitle) title.textContent = nextTitle;
    if (title.hidden !== titleHidden) title.hidden = titleHidden;
    const columns = dialog.querySelector('.agy-swarm-columns');
    const columnsHidden = !next;
    if (columns.hidden !== columnsHidden) columns.hidden = columnsHidden;
    this.notice(dialog, next ? '' : raw?.unavailable === 'remote'
      ? '远程 Swarm 看板需在 Agy 中打开。' : '当前会话还没有 Swarm 看板。');
    board.data = next;
    if (!next) {
      board.renderedPosts = null;
      board.postNodes = null;
      dialog.querySelector('.agy-swarm-select').hidden = true;
      this.setMember(board, null);
      return;
    }
    let wasAtEnd = false;
    if (!this.sameMembers(previous?.members, next.members)) {
      if (board.member !== null && !next.members.some(member => member.name === board.member)) {
        this.setMember(board, null);
      }
      const feed = dialog.querySelector('.agy-swarm-posts');
      wasAtEnd = feed.scrollHeight - feed.clientHeight - feed.scrollTop <= 1;
      this.renderMembers(board, next.members);
      this.paintFilter(board);
    }
    this.renderPosts(board, wasAtEnd);
  },

  postNode(post) {
    const item = el('article', 'msg message-with-header agy-swarm-post');
    const header = el('div', 'message-header');
    if (post.agent) header.append(el('strong', '', '@' + post.agent));
    if (post.time) header.append(el('time', 'message-time', fmtTime(post.time)));
    const bubble = el('div', 'message-bubble has-mb');
    const message = el('div', 'mb');
    message.innerHTML = md(post.text, true);
    bubble.append(message);
    item.append(header, bubble);
    return item;
  },

  renderPosts(board, wasAtEnd = false) {
    const {dialog, data, member, visiblePosts} = board;
    const feed = dialog.querySelector('.agy-swarm-posts');
    const allPosts = data.posts || [];
    if (board.renderedPosts !== allPosts) {
      const oldAll = board.renderedPosts || [];
      const oldNodes = board.postNodes || [];
      board.postNodes = allPosts.map((post, index) =>
        index < oldAll.length && this.samePost(oldAll[index], post) ? oldNodes[index] : null);
      board.renderedPosts = allPosts;
    }
    const oldPosts = visiblePosts || [];
    const nextEntries = [];
    for (let index = 0; index < allPosts.length; index++) {
      const post = allPosts[index];
      if (member === null || post.agent === member) nextEntries.push({post, index});
    }
    const nextPosts = nextEntries.map(entry => entry.post);
    const appended = oldPosts.length <= nextPosts.length
      && (!oldPosts.length || (this.samePost(oldPosts[oldPosts.length - 1], nextPosts[oldPosts.length - 1])
        && oldPosts.every((post, index) => this.samePost(post, nextPosts[index]))));
    if (visiblePosts && appended && oldPosts.length === nextPosts.length) {
      if (wasAtEnd) feed.scrollTop = feed.scrollHeight;
      return;
    }
    const follow = wasAtEnd || !visiblePosts || feed.scrollHeight - feed.clientHeight - feed.scrollTop < 24;
    board.visiblePosts = nextPosts;
    if (!appended || !oldPosts.length) feed.replaceChildren();
    const slice = nextEntries.slice(appended ? oldPosts.length : 0);
    if (slice.length) {
      const fragment = document.createDocumentFragment();
      for (const {post, index} of slice) {
        let node = board.postNodes[index];
        if (!node) node = board.postNodes[index] = this.postNode(post);
        fragment.append(node);
      }
      feed.append(fragment);
    }
    if (!nextPosts.length) feed.append(el('p', 'agy-swarm-empty', member === null ? '暂无帖子' : '该成员暂无帖子'));
    if (follow) feed.scrollTop = feed.scrollHeight;
  },

  renderMembers(board, members) {
    const {dialog} = board;
    const roster = dialog.querySelector('.agy-swarm-roster');
    const list = roster.querySelector('ul');
    const select = dialog.querySelector('.agy-swarm-select');
    const focused = list.contains(document.activeElement) ? document.activeElement.dataset.member : null;
    const restoreFocus = roster.contains(document.activeElement) || select === document.activeElement;
    let focusTarget;
    const states = {RUNNING:'运行中', WAITING:'等待中', STOPPED:'已停止',
      STARTING:'启动中', PARKED:'等待中', KILLED:'已结束'};
    const roles = {coordinator:'协调者', worker:'成员', verifier:'验证者',
      monitor:'监控员', narrator:'进度记录'};
    const existing = new Map();
    for (const item of list.children) {
      const button = item.firstElementChild;
      if (button?.dataset?.member) existing.set(button.dataset.member, item);
    }
    const rows = members.map(member => {
      let item = existing.get(member.name);
      let button = item?.firstElementChild;
      if (!item || !button) {
        item = el('li');
        button = el('button', 'agy-swarm-member');
        button.type = 'button';
        button.dataset.member = member.name;
        button.setAttribute('aria-controls', 'agy-swarm-post-list');
        button.onclick = () => this.selectMember(board, member.name);
        item.append(button);
      }
      const state = member.killed ? states.KILLED : states[member.phase] || member.phase;
      const detail = [roles[member.role] || member.role, state].filter(Boolean).join(' · ');
      const model = member.model || '';
      if (button._detailText !== detail || button._modelText !== model) {
        button._detailText = detail;
        button._modelText = model;
        button.replaceChildren(
          el('strong', '', '@' + member.name),
          el('span', 'agy-swarm-member-detail', detail),
          ...(model ? [el('span', 'agy-swarm-member-detail', model)] : []),
        );
      }
      if (member.name === focused) focusTarget = button;
      return item;
    });
    roster.hidden = select.hidden = !members.length;
    if (select.length !== members.length + 1 || members.some(({name}, index) => select.options[index + 1].value !== name)) {
      select.replaceChildren(select.options[0], ...members.map(({name}) => new Option(`@${name}`, name)));
    }
    while (list.children.length > rows.length) list.lastElementChild.remove();
    rows.forEach((row, index) => {
      if (list.children[index] !== row) list.insertBefore(row, list.children[index] || null);
    });
    if (restoreFocus && (focused !== null || roster.hidden)) {
      const fallback = dialog.querySelector(roster.hidden ? '.modal-close' : '.agy-swarm-all');
      const target = focusTarget || fallback;
      if (document.activeElement !== target) target.focus({preventScroll: true});
    }
  },
};
