/* 一次性原型：注入侧栏与顶栏。?theme=dark|light  ?menu=1 展开头像菜单 */
(function () {
  var q = new URLSearchParams(location.search);
  document.documentElement.setAttribute('data-theme', q.get('theme') === 'dark' ? 'dark' : 'light');
  var P = {
    grid: 'M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z',
    swap: 'M7 4 3 8l4 4M3 8h14M17 20l4-4-4-4M21 16H7',
    users: 'M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2M9 11a4 4 0 1 0 0-8 4 4 0 0 0 0 8M22 21v-2a4 4 0 0 0-3-3.9M16 3.1a4 4 0 0 1 0 7.8',
    shield: 'M12 3 4 6v6c0 5 3.4 8 8 9 4.6-1 8-4 8-9V6z',
    pulse: 'M3 12h4l3-8 4 16 3-8h4',
    scroll: 'M8 3h9a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6M9 8h6M9 12h6M9 16h4',
    search: 'M11 18a7 7 0 1 0 0-14 7 7 0 0 0 0 14M21 21l-4.3-4.3',
    chev: 'm9 6 6 6-6 6',
    menu: 'M4 6h16M4 12h16M4 18h16',
    lock: 'M6 11V8a6 6 0 0 1 12 0v3M5 11h14v10H5z',
    refresh: 'M20 11a8 8 0 0 0-14-4L4 9M4 4v5h5M4 13a8 8 0 0 0 14 4l2-2M20 20v-5h-5',
    alert: 'M12 3 2 20h20zM12 10v5M12 18v.5',
    pause: 'M8 5v14M16 5v14',
    logout: 'M15 4h4a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2h-4M10 17l-5-5 5-5M5 12h12',
    link: 'M10 14a5 5 0 0 0 7 0l3-3a5 5 0 0 0-7-7l-1 1M14 10a5 5 0 0 0-7 0l-3 3a5 5 0 0 0 7 7l1-1',
    play: 'M6 4l14 8-14 8z',
    x: 'M6 6l12 12M18 6 6 18',
    check: 'm5 12 5 5 9-10',
    info: 'M12 8v.5M12 11v6M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18'
  };
  window.ico = function (n) { return '<svg class="i" viewBox="0 0 24 24"><path d="' + P[n] + '"/></svg>'; };
  document.querySelectorAll('[data-i]').forEach(function (e) { e.innerHTML = ico(e.dataset.i) + e.innerHTML; });
  var B = document.body, act = B.dataset.active || '总览', crumb = B.dataset.crumb || '平台运行';
  function item(ic, t, extra) { return '<a class="nav-i' + (t === act ? ' on' : '') + '">' + ico(ic) + t + (extra || '') + '</a>'; }
  function fold(n, list) { return '<details class="fold"><summary>' + ico('lock').replace('class="i"', 'class="i" style="width:14px;height:14px"') + '当前角色不可用（' + n + '）</summary>' + list.map(function (x) { return '<a class="nav-i">' + ico(x[0]) + x[1] + '</a>'; }).join('') + '</details>'; }
  var side = '<div class="brand"><b>撮</b><span>撮合平台<small>管理后台 · 生产</small></span></div>' +
    '<div class="nav-g">' + item('grid', '总览', '<span class="badge">1</span>') + '</div>' +
    '<div class="nav-g"><div class="nav-h">交易与合约</div>' + item('swap', '交易控制') + item('scroll', '合约目录') + item('pulse', '市场统计') + '</div>' +
    '<div class="nav-g"><div class="nav-h">账户与用户</div>' + fold(2, [['users', '用户查询'], ['users', '子账号']]) + '</div>' +
    '<div class="nav-g"><div class="nav-h">风控与资金</div>' + fold(3, [['shield', '风控参数'], ['swap', '资金划转'], ['shield', '保险基金']]) + '</div>' +
    '<div class="nav-g"><div class="nav-h">平台运行</div>' + item('pulse', '子系统状态') + item('scroll', '待办与意图') + '</div>' +
    '<div class="nav-g"><div class="nav-h">审计与记录</div>' + fold(2, [['scroll', '操作审计'], ['scroll', '导出记录']]) + '</div>';
  var top = '<a class="menu-btn">' + ico('menu') + '</a><div class="crumb"><span class="pre">' + crumb + '</span><span class="sepx">' + ico('chev') + '</span><b>' + act + '</b></div><div class="sp"></div>' +
    '<div class="strip" role="status"><span class="s-ok hide-m">● 健康 6</span><span class="s-bad opt">▲ 异常 1</span><span class="s-warn opt">◌ 不可达 1</span><span class="s-warn opt">⏱ 过期 2</span><span class="late">✕ 迟到 1</span></div>' +
    '<a class="cmdk">' + ico('search') + '<span>搜索与命令</span><kbd>⌘K</kbd></a>' +
    '<div class="amenu-wrap"><div class="avatar" tabindex="0">张</div><div class="amenu' + (q.get('menu') ? ' open' : '') + '">' +
    '<div class="am-who"><div class="avatar">张</div><div><b>zhang-ops</b><small>紧急停止员 · 站 A</small></div></div>' +
    '<div class="am-row">主题<span class="seg"><i>跟随</i><i class="on">浅色</i><i>深色</i></span></div>' +
    '<div class="am-row">语言<span class="seg"><i class="on">简体中文</i><i>EN</i></span></div>' +
    '<div class="am-row">观测站<span class="muted mono">/dash/</span></div>' +
    '<div class="am-row out">' + ico('logout') + '<span style="flex:1;margin-left:8px">退出登录</span></div></div></div>';
  var s = document.getElementById('side'), t = document.getElementById('top');
  if (s) s.innerHTML = side; if (t) t.innerHTML = top;
  var av = document.querySelector('.amenu-wrap .avatar');
  if (av) av.addEventListener('click', function () { document.querySelector('.amenu').classList.toggle('open'); });
  if (q.get('theme') === 'dark') { var a = document.querySelectorAll('.amenu .seg i'); if (a[1]) a[1].classList.remove('on'); if (a[2]) a[2].classList.add('on'); }
})();
