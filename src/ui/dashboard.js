'use strict';
const $ = (id) => document.getElementById(id);
const svgPaths = {
  power: 'M12 2v10 M6 5a9 9 0 1 0 12 0',
  refresh: 'M20 10a8 8 0 1 0-1 7 M20 4v6h-6',
  sliders:
    'M3 7h3m4 0h11M3 17h11m4 0h3M10 7a2 2 0 1 1-4 0 2 2 0 1 1 4 0M18 17a2 2 0 1 1-4 0 2 2 0 1 1 4 0',
  broom: 'M21 3l-9 9m-2-2 4 4-3 7H3v-8zM8 17l-1 4m8 0h6',
  arrow: 'M4 12h16m-6-6 6 6-6 6',
  search: 'M17 10a7 7 0 1 1-14 0 7 7 0 1 1 14 0Zm-2 5 6 6',
  close: 'M6 6l12 12M18 6 6 18',
  next: 'm9 6 6 6-6 6',
  folder: 'M3 6a1 1 0 0 1 1-1h6l2 2h8a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1zM3 10h18',
  cube: 'm12 2 9 5v10l-9 5-9-5V7zM3 7l9 5 9-5m-9 5v10M7.5 4.5l9 5',
  layers: 'M2 7l10-5 10 5-10 5zM2 12l10 5 10-5M2 17l10 5 10-5',
  disk: 'M2 14 5 5h14l3 9v5H2zM2 14h20M6 16.5h.5m3 0h.5',
  terminal: 'm4 6 6 6-6 6m9 0h7',
  copy: 'M9 9h12v12H9zM15 6V3H3v12h3',
};
function icon(key, el = document.createElement('i')) {
  el.setAttribute('aria-hidden', 'true');
  el.innerHTML = '<svg viewBox="0 0 24 24"><path d="' + svgPaths[key] + '"/></svg>';
  return el;
}
document.querySelectorAll('[data-icon]').forEach((el) => icon(el.dataset.icon, el));
function node(tag, cls = '', text) {
  const el = document.createElement(tag);
  if (cls) el.className = cls;
  if (text != null) el.textContent = text;
  return el;
}
const div = (cls, text) => node('div', cls, text);
const span = (cls, text) => node('span', cls, text);
function button(label, cls, action) {
  const b = node('button', cls, label);
  b.onclick = action;
  return b;
}
const MiB = 1048576;
function parts(bytes) {
  if (!Number.isFinite(bytes)) return ['未知', ''];
  const i = bytes > 0 ? Math.min(4, Math.floor(Math.log(bytes) / Math.log(1024))) : 0;
  const v = bytes / 1024 ** i;
  return [Number(v.toFixed(v >= 100 ? 1 : 2)).toString(), ['B', 'KiB', 'MiB', 'GiB', 'TiB'][i]];
}
const fmt = (n) => parts(n).join(' ').trim();
const leaf = (path) => path.split(/[/\\]/).filter(Boolean).pop() || path;
function metric(id, n) {
  const [v, u] = parts(n);
  $(id).replaceChildren(v, span('', u));
}
function pair(key, value, cls = '') {
  const kv = div('kv');
  kv.append(span('', key), span(cls, value ?? '—'));
  return kv;
}
const actions = {
  busy: '使用中',
  keep: '保留',
  changed: '已变化',
  failed: '检查失败',
  interrupted: '回收残留',
  'would-recover': '清理残留',
  'would-remove': '整项回收',
  'would-trim': '清理增量',
};
const routes = {
  none: '非 Cargo 项目',
  shared: '共享缓存',
  private: '私有缓存',
  native: 'Cargo 原生目录',
  blocked: '已阻止构建',
};
const reasons = {
  'no Cargo.toml found': '当前目录及上级目录中没有 Cargo.toml。',
  'eligible trusted project': '符合共享条件，工作区产物单独标识，共用依赖由 Cargo 判断能否复用。',
  'existing private build': '沿用已有私有缓存，避免重新编译。',
  'sharing disabled': '当前没有配置共享目录。',
  'outside trusted root': '项目位于可信目录之外。',
  'existing native intermediates': '检测到原生编译产物，继续在项目内复用。',
  'custom Cargo layout': '项目使用自定义目标路径，沿用 Cargo 配置。',
  'explicit Cargo directory': '环境中已显式指定构建目录。',
  'existing compiler wrapper': '本次命令使用编译器包装器，缓存单独存放，普通构建仍可共享。',
  'possible source or workspace override': '清单包含工作区声明或依赖来源覆盖，保守使用私有缓存。',
  'Cargo configuration or nonstandard project layout': '检测到 Cargo 配置或非常规布局，使用私有缓存。',
  'dependency outside trusted tree or noncanonical path': '本地依赖在可信目录之外，或路径需要额外解析。',
};
const dataText = $('snapshot').textContent;
const offline = dataText.startsWith('{');
let token = '',
  data,
  tab = 'cache',
  external = false,
  reverse = false,
  closed = false,
  toastTimer,
  idleTimer;
const live = !offline && location.protocol === 'http:' && location.hostname === '127.0.0.1';
function toast(text) {
  clearTimeout(toastTimer);
  $('toast').textContent = text;
  $('toast').hidden = false;
  toastTimer = setTimeout(() => ($('toast').hidden = true), 3500);
}
function notice(text) {
  $('notice').textContent = text;
  $('notice').hidden = !text;
}
function endSession(message) {
  closed = true;
  clearTimeout(idleTimer);
  token = '';
  try {
    sessionStorage.removeItem('rba');
  } catch {}
  $('tools').hidden = true;
  $('exit').hidden = true;
  $('modal').close();
  $('mode').className = 'off';
  $('mode').textContent = '会话已结束';
  notice(message);
  if (data && external) showRows();
}
async function request(path) {
  const lost = '本机会话不可用。请在终端重新运行 rba ui。';
  if (!live || closed || !token) {
    endSession(lost);
    throw Error(lost);
  }
  clearTimeout(idleTimer);
  let r, body;
  try {
    r = await fetch('/' + path, {
      method: 'POST',
      headers: { 'X-RBA-Session': token },
      cache: 'no-store',
      credentials: 'omit',
      redirect: 'error',
    });
    if (r.status === 403) throw Error(lost);
    body = await r.json();
  } catch {
    endSession(lost);
    throw Error(lost);
  }
  if (closed) throw Error(lost);
  clearTimeout(idleTimer);
  // One timer for the local session. Never poll or keep the server alive.
  idleTimer = setTimeout(
    () => endSession('本机会话已超时。可继续查看已有数据，修改设置请重新运行 rba ui。'),
    300000,
  );
  if (!r.ok) {
    if (
      body.error === 'settings changed, refresh the dashboard' ||
      body.error === 'stale preview' ||
      body.error === 'preview a policy first'
    )
      throw Error('设置或预览已变更，请刷新界面后重新预览。');
    if (body.error === 'reserve must be smaller than the cache filesystem')
      throw Error('最低可用空间必须小于磁盘总容量。');
    throw Error(body.error);
  }
  return body;
}
function titleFor(item) {
  if (!item.owner) return leaf(item.path);
  if (item.state === 'interrupted') return '回收残留 · ' + leaf(item.path);
  if (item.clippy) return 'Clippy · ' + leaf(item.owner);
  if (item.wrapped) return '编译器包装器 · ' + leaf(item.owner);
  return item.owner.startsWith('shared:') ? '共享组 · ' + leaf(item.owner.slice(7)) : leaf(item.owner);
}
function openModal(title, ...children) {
  $('modalTitle').textContent = title;
  $('content').replaceChildren(...children);
  if (!$('modal').open) $('modal').showModal();
  $('modal').scrollTop = 0;
}
$('dismiss').onclick = () => $('modal').close();
$('modal').onclick = (e) => {
  if (e.target !== $('modal')) return;
  const rect = e.target.getBoundingClientRect();
  if (e.clientX < rect.left || e.clientX > rect.right || e.clientY < rect.top || e.clientY > rect.bottom)
    e.target.close();
};
function showItem(item) {
  const bits = [pair('占用空间', fmt(item.bytes))];
  if (item.owner) {
    bits.push(
      pair('增量数据', fmt(item.incremental_bytes)),
      pair('计划动作', actions[item.action]),
      pair('选中逻辑大小', fmt(item.selected_bytes)),
      pair('所属路径', item.owner.replace(/^shared:/, ''), 'path'),
    );
  } else {
    bits.push(div('hint', '由 Cargo 或项目管理，RBA 不会清理此目录。'));
  }
  for (const path of item.trim_paths ?? []) bits.push(pair('拟清理', path, 'path'));
  bits.push(pair('实际目录', item.path, 'path'));
  if (item.error) bits.push(div('notice', item.error));
  openModal(titleFor(item), ...bits);
}
function empty(title, text) {
  const b = div('empty');
  b.append(icon('layers'), node('h3', '', title), node('p', '', text));
  return b;
}
// Keep the scan only for this snapshot. Switching tabs or searching while
// it runs does not start another walk through the Cargo directories.
let scanning;
async function readExternal(report) {
  if (closed || scanning === report) return;
  scanning = report;
  try {
    report.unmanaged = await request('external');
  } catch (e) {
    notice(e.message);
  } finally {
    if (scanning === report) scanning = null;
    if (report === data.report && (report.unmanaged || closed)) showRows();
  }
}
function showRows() {
  const r = data.report;
  const list = $('list');
  list.replaceChildren();
  $('managed').setAttribute('aria-pressed', !external);
  $('external').setAttribute('aria-pressed', external);
  $('sort').hidden = external;
  $('external').querySelector('span').textContent = r.unmanaged?.length ?? '按需';
  if (external && !r.unmanaged) {
    list.append(
      div('empty', closed ? '当前未读取非受管目录，请重新运行 rba ui。' : '正在统计项目和 Cargo 目录…'),
    );
    readExternal(r);
    return;
  }
  const source = external ? r.unmanaged : r.entries;
  const query = $('query').value.trim().toLowerCase();
  const key = external ? 'bytes' : $('sort').value;
  const rows = source
    .filter((x) => [x.owner, x.path, titleFor(x)].join(' ').toLowerCase().includes(query))
    .sort((a, b) => b[key] - a[key]);
  if (!rows.length) {
    const box = query
      ? empty('没有匹配的目录', '试试项目名或路径中的一部分。')
      : external
        ? empty('没有找到非受管目录', '这里只列出 Cargo 下载目录和当前项目的默认 target。')
        : empty('还没有受管缓存', '首次通过 RBA 构建符合条件的项目后，缓存会显示在这里。');
    if (query)
      box.append(
        button('清除搜索', 'link', () => {
          $('query').value = '';
          showRows();
        }),
      );
    else if (!external) box.append(button('查看项目诊断', 'link', () => switchTab('doctor')));
    list.append(box);
    return;
  }
  const head = div('grid cols');
  (external
    ? ['目录', '占用空间', '管理方', '计划动作', '选中大小', '']
    : ['项目 / 共享组', '缓存占用', '闲置时间', '计划动作', '选中大小', '']
  ).forEach((t, i) => head.append(span(i === 4 ? 'right' : '', t)));
  list.append(head);
  const max = rows.reduce((n, x) => Math.max(n, x.bytes || 0), 1);
  for (const x of rows) {
    const line = button('', 'entry grid', () => showItem(x));
    const shared = x.owner?.startsWith('shared:');
    const id = div('ident'),
      title = div('clip'),
      tile = span(shared ? 'tile shared' : 'tile');
    tile.append(icon(external ? 'disk' : shared ? 'layers' : 'cube'));
    const path = x.owner?.replace(/^shared:/, '') || x.path;
    title.append(node('b', 'clip', titleFor(x)), node('small', 'clip path', path));
    id.title = path;
    id.append(tile, title);
    const weight = div('');
    weight.append(node('b', '', fmt(x.bytes)));
    const bar = div('track'),
      regular = span(shared ? 'shared' : ''),
      inc = span('');
    regular.style.width = (100 * ((x.bytes || 0) - (x.incremental_bytes || 0))) / max + '%';
    inc.style.width = (100 * (x.incremental_bytes || 0)) / max + '%';
    bar.append(regular, inc);
    weight.append(bar);
    const pill = span(
      'pill' + (x.selected_bytes ? ' hot' : x.action === 'busy' ? ' green' : ''),
      external ? '不处理' : actions[x.action],
    );
    line.append(
      id,
      weight,
      span('', external ? 'Cargo' : x.age_days ? x.age_days + ' 天' : '不足 1 天'),
      pill,
      span('right', x.selected_bytes ? fmt(x.selected_bytes) : '—'),
      icon('next'),
    );
    list.append(line);
  }
}
function switchTab(name) {
  tab = name;
  const labels = { cache: '构建缓存', sharing: '共享关系', doctor: '项目诊断' };
  for (const key in labels) $(key).hidden = key !== tab;
  document
    .querySelectorAll('nav button')
    .forEach((b) =>
      b.dataset.tab === tab ? b.setAttribute('aria-current', 'page') : b.removeAttribute('aria-current'),
    );
  $('heading').textContent = labels[tab];
}
function sharing() {
  const graph = data.observed,
    box = $('sharing'),
    root = data.project.share_root;
  box.replaceChildren();
  const card = div('card panel');
  card.append(
    node('h2', '', root ? '可信父目录' : '尚未开启共享'),
    node('p', 'path', root || '仅将相互信任的项目放在同一共享目录下。'),
  );
  if (!root) {
    card.append(pair('按需启用', 'rba share --root /absolute/path', 'path'));
    box.append(card);
    return;
  }
  card.append(
    pair('已观察项目', Object.keys(graph.projects).length + ' 个'),
    pair('范围', '基于已读取的本地清单，含传递路径和可选依赖。项目有依赖关系不代表编译产物已命中。'),
  );
  box.append(card);
  const grid = div('card'),
    bar = div('row tablebar'),
    flip = button(reverse ? '按项目查看' : '按依赖查看', 'btn', () => {
      reverse = !reverse;
      sharing();
    });
  bar.append(node('h3', '', reverse ? '本地依赖与已知使用方' : '项目与本地依赖'), flip);
  grid.append(bar);
  const grouped = new Map();
  for (const [project, dirs] of Object.entries(graph.projects)) {
    if (!reverse) grouped.set(project, dirs);
    else
      for (const dir of dirs) {
        if (!grouped.has(dir)) grouped.set(dir, []);
        grouped.get(dir).push(project);
      }
  }
  function pathLabel(path) {
    const el = div('');
    el.append(node('h3', '', leaf(path)), div('path', path));
    return el;
  }
  for (const [from, to] of grouped) {
    const row = div('graph'),
      deps = div('');
    for (const path of to) deps.append(pathLabel(path));
    if (!to.length) deps.append(node('small', '', '无已记录的本地路径依赖'));
    row.append(pathLabel(from), icon('arrow'), deps);
    grid.append(row);
  }
  if (!grouped.size)
    grid.append(empty('还没有可显示的关系', '构建可信目录内使用本地路径依赖的项目后，再次查看。'));
  box.append(grid);
  if (graph.unverified.length) {
    const unknown = div('card panel');
    unknown.append(node('h3', '', '待核实的项目'));
    for (const path of graph.unverified) unknown.append(div('path', path));
    box.append(unknown);
  }
}
function doctor() {
  const p = data.project,
    a = div('card panel'),
    b = div('card panel');
  a.append(
    node('h2', '', '预计使用 · ' + routes[p.route]),
    node('p', '', reasons[p.reason] || p.reason),
    pair('当前目录', p.cwd, 'path'),
    pair('工作区', p.workspace, 'path'),
    pair('预计构建目录', p.build_dir, 'path'),
    pair('共享根目录', p.share_root, 'path'),
  );
  if (p.cache_busy === true)
    a.append(pair('并发提示', '缓存正在使用或受保护。同一构建配置的并发任务可能需要等待。'));
  b.append(
    node('h2', '', '空间策略'),
    node('p', '', '对普通构建命令的预测。实际命令参数、环境和并发状态可能改变结果。'),
    pair('缓存根目录', p.cache_root, 'path'),
    pair('自动回收', p.automatic ? '开启' : '关闭'),
    pair('缓存预算', fmt(p.budget_bytes)),
    pair('最低可用空间', p.min_free_bytes ? fmt(p.min_free_bytes) : '未设置'),
    pair('环境覆盖', data.overrides.join(', ') || '无'),
  );
  $('doctor').replaceChildren(a, b);
}
function render() {
  const { project: p, report: r } = data;
  $('app').hidden = false;
  $('context').replaceChildren(
    icon('folder'),
    span('clip', p.workspace || p.cwd),
    node('em', '', routes[p.route]),
  );
  $('context').title = '查看当前项目诊断';
  const inc = r.entries.reduce((s, e) => s + e.incremental_bytes, 0),
    remainder = r.managed_bytes - inc - r.interrupted_bytes;
  const pct = (100 * r.managed_bytes) / r.budget_bytes;
  $('pct').textContent =
    pct > 999 ? '999%+' : pct > 0 && pct < 0.1 ? '<0.1%' : Number(pct.toFixed(1)) + '%';
  const denom = Math.max(r.managed_bytes, r.budget_bytes);
  let offset = 0;
  $('split').replaceChildren();
  [
    ['arc', '编译产物', remainder],
    ['incarc', '增量数据', inc],
    ['trasharc', '回收残留', r.interrupted_bytes],
  ].forEach(([id, label, v]) => {
    const amount = (100 * v) / denom;
    $(id).setAttribute('stroke-dasharray', amount + ' ' + (100 - amount));
    $(id).setAttribute('stroke-dashoffset', -offset);
    offset += amount;
    if (!v && id === 'trasharc') return;
    const stat = div('');
    stat.append(node('small', '', label), node('b', '', fmt(v)));
    $('split').append(stat);
  });
  $('limitMode').textContent = r.strict ? '严格模式' : '默认模式';
  $('limit').textContent =
    '总预算 ' +
    fmt(r.budget_bytes) +
    '  ·  ' +
    (r.over_budget_bytes
      ? '已超出 ' + fmt(r.over_budget_bytes)
      : '剩余 ' + fmt(r.budget_bytes - r.managed_bytes));
  metric('total', r.managed_bytes);
  metric('savings', r.estimated_reclaimable_bytes);
  $('remaining').textContent = fmt(r.remaining_bytes);
  $('available').textContent = fmt(r.available_bytes);
  const count = r.entries.filter((x) => x.selected_bytes > 0).length;
  $('impact').textContent = count
    ? '涉及 ' + count + ' 个缓存目录，选中逻辑大小 ' + fmt(r.selected_bytes)
    : r.over_budget_bytes || !r.complete
      ? '暂无可回收项'
      : '按当前策略，无需回收';
  const warn = $('warnings');
  warn.replaceChildren();
  if (!r.complete)
    warn.append(
      div(
        'notice',
        '部分目录未能统计。已知用量仅供参考。' +
          r.errors.map((e) => e.path + ' · ' + e.error).join(' / '),
      ),
    );
  if (r.free_deficit_bytes)
    warn.append(
      div('notice', '磁盘可用空间还差 ' + fmt(r.free_deficit_bytes) + '。受管构建会在启动前停止。'),
    );
  if (r.remaining_over_budget_bytes)
    warn.append(
      div(
        'notice',
        '按当前计划回收后仍超出预算 ' +
          fmt(r.remaining_over_budget_bytes) +
          '。请检查正在使用或受近期保护的缓存。',
      ),
    );
  if (!r.automatic) warn.append(div('notice', '自动回收已关闭，当前只显示手动回收计划。'));
  $('managed').querySelector('span').textContent = r.entries.length;
  $('stamp').textContent =
    (offline ? '本地快照' : '更新于') +
    ' · ' +
    new Date(data.timestamp * 1000).toLocaleString('zh-CN', { hour12: false });
  $('version').textContent = 'Rust Build Assistant  /  v' + data.version;
  showRows();
  sharing();
  doctor();
  switchTab(tab);
}

function plan(report, showCommand) {
  const b = div('');
  b.append(
    pair('预计可回收', fmt(report.estimated_reclaimable_bytes)),
    pair('选中逻辑大小', fmt(report.selected_bytes)),
    pair('回收后占用', fmt(report.remaining_bytes)),
  );
  if (report.remaining_over_budget_bytes)
    b.append(div('notice', '仍会超出预算 ' + fmt(report.remaining_over_budget_bytes)));
  if (report.free_deficit_bytes) b.append(div('notice', '可用空间低于指定值，下一次受管构建将被阻止。'));
  if (!report.complete) b.append(div('notice', '统计不完整，请先检查目录和权限。'));
  for (const item of report.entries) {
    if (!item.selected_bytes && item.action !== 'busy') continue;
    b.append(
      pair(
        actions[item.action],
        titleFor(item) + (item.selected_bytes ? ' · ' + fmt(item.selected_bytes) : ''),
      ),
    );
    for (const path of item.trim_paths ?? []) b.append(pair('拟清理', path, 'path'));
  }
  if (showCommand) {
    b.append(
      div(
        'hint',
        '这里只做预览。若需手动回收，请在相同环境中重新运行 rba gc 核对，再运行 rba gc --apply。',
      ),
    );
    b.append(pair('检查命令', 'rba gc --json', 'path'));
  }
  return b;
}
function editor() {
  const r = data.report,
    content = div('');
  if (data.overrides.length) {
    content.append(
      div('notice', '当前环境变量覆盖了保存值，请移除覆盖后重新打开界面。'),
      div('path', data.overrides.join(', ')),
    );
    openModal('空间策略', content);
    return;
  }
  content.append(
    div(
      'hint',
      '预算作用于同一 RBA_HOME 下的全部受管缓存。严格模式在命令退出后检查用量，编译期间可以临时超出预算。',
    ),
  );
  const inputs = div('editor');
  function input(title, n, min) {
    const label = node('label', '', title),
      i = node('input');
    i.type = 'number';
    i.value = n;
    i.min = min;
    i.max = 17592186044415;
    i.required = true;
    label.append(i);
    inputs.append(label);
    return i;
  }
  const budget = input('严格预算（MiB）', r.budget_bytes / MiB, 1);
  const reserve = input('最低可用（MiB）', r.min_free_bytes / MiB, 0);
  const row = div('row'),
    presets = div('actions'),
    error = div('notice'),
    result = div('');
  error.hidden = true;
  error.setAttribute('role', 'alert');
  function clear() {
    result.replaceChildren();
    error.hidden = true;
  }
  for (const n of [1, 4, 8, 16]) {
    presets.append(
      button(n + ' GiB', 'btn', () => {
        budget.value = n * 1024;
        clear();
      }),
    );
  }
  inputs.oninput = clear;
  const reset = button('预览恢复默认值', 'link', () => preview(true));
  const tryIt = button('预览严格模式', 'btn primary', () => preview(false));
  row.append(reset, tryIt);
  content.append(
    inputs,
    presets,
    div('hint', '最低可用设为 0 时关闭启动前检查。预算太小可能导致反复重编。'),
    row,
    error,
    result,
  );
  const disable = (value) =>
    content.querySelectorAll('input,button').forEach((x) => (x.disabled = value));
  function showError(e) {
    error.textContent = e.message;
    error.hidden = false;
  }
  async function preview(defaults) {
    clear();
    if (!defaults && (!budget.reportValidity() || !reserve.reportValidity())) return;
    disable(true);
    try {
      const v = await request(
        defaults ? 'preview/reset' : 'preview/' + Number(budget.value) + '/' + Number(reserve.value),
      );
      result.append(
        node('h3', '', defaults ? '默认策略 · 20 GiB' : '严格模式 · ' + fmt(v.budget_bytes)),
        plan(v, false),
      );
      if (!v.revision) return;
      const confirm = button(defaults ? '确认恢复默认' : '确认保存策略', 'btn primary', async () => {
        disable(true);
        try {
          await request('save/' + v.revision);
          $('modal').close();
          toast('已保存，未执行清理');
          await refresh();
        } catch (e) {
          clear();
          showError(e);
          disable(false);
        }
      });
      const actions = div('actions');
      actions.append(confirm);
      const hint = !r.automatic
        ? '自动回收已关闭，保存后仍需手动回收。'
        : defaults
          ? '恢复默认策略将保护近期使用的缓存。'
          : '下次受管命令结束后可能回收最近使用的缓存。';
      result.append(div('hint', hint + '保存时不会立即删除。'), actions);
      confirm.scrollIntoView({ block: 'nearest' });
    } catch (e) {
      showError(e);
    } finally {
      disable(false);
    }
  }
  openModal('空间策略', content);
}
async function refresh() {
  $('refresh').disabled = true;
  $('policy').disabled = true;
  notice('');
  try {
    data = await request('state');
    render();
  } catch (e) {
    notice(e.message);
  } finally {
    $('loading').hidden = true;
    $('refresh').disabled = false;
    $('policy').disabled = false;
  }
}
document
  .querySelectorAll('nav button')
  .forEach((btn) => (btn.onclick = () => switchTab(btn.dataset.tab)));
$('context').onclick = () => switchTab('doctor');
$('query').oninput = showRows;
$('sort').onchange = showRows;
for (const id of ['managed', 'external'])
  $(id).onclick = () => {
    external = id === 'external';
    $('query').value = '';
    showRows();
  };
$('details').onclick = () => openModal('回收计划', plan(data.report, !offline));
$('policy').onclick = editor;
$('refresh').onclick = refresh;
$('exit').onclick = async () => {
  try {
    await request('close');
  } catch (e) {
    notice(e.message);
    return;
  }
  endSession('本地服务已退出。此页面保留最后一次读取的数据，可以关闭。');
};
if (offline) {
  $('mode').className = 'off';
  $('mode').textContent = '离线快照';
  $('tools').hidden = true;
  $('exit').hidden = true;
  $('loading').hidden = true;
  data = JSON.parse(dataText);
  render();
} else if (live) {
  token = location.hash.slice(1);
  if (!token) {
    try {
      token = sessionStorage.getItem('rba') || '';
    } catch {}
  }
  if (token) {
    try {
      sessionStorage.setItem('rba', token);
    } catch {}
    history.replaceState(null, '', location.pathname);
  }
  $('mode').textContent = '本机会话';
  window.addEventListener('pagehide', () => {
    if (!closed && token)
      fetch('/leave', { method: 'POST', keepalive: true, headers: { 'X-RBA-Session': token } }).catch(
        () => {},
      );
  });
  refresh();
} else {
  $('loading').textContent = '请通过 rba ui 打开本地界面，或使用 rba ui --export 导出快照。';
}
