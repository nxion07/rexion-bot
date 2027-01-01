(function () {
  'use strict';

  var state = {
    me: null,
    guildId: null,
    data: null,
    resources: null,
    tab: 'overview',
    shellBuilt: false
  };

  var app = document.getElementById('app');

  function esc(value) {
    return String(value == null ? '' : value)
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }

  function toast(message, isError) {
    var el = document.getElementById('toast');
    if (!el) return;
    el.textContent = message;
    el.className = 'toast' + (isError ? ' error' : '');
    el.hidden = false;
    clearTimeout(toast.timer);
    toast.timer = setTimeout(function () {
      el.hidden = true;
    }, 3400);
  }

  async function api(path, options) {
    var opts = options || {};
    var init = {
      method: opts.method || 'GET',
      headers: {},
      credentials: 'same-origin'
    };
    if (opts.body !== undefined) {
      init.headers['Content-Type'] = 'application/json';
      init.body = JSON.stringify(opts.body);
    }
    if (state.me && state.me.csrf) {
      init.headers['X-CSRF-Token'] = state.me.csrf;
    }
    var response;
    try {
      response = await fetch(path, init);
    } catch (err) {
      throw new Error('Network error. Check your connection and try again.');
    }
    var payload = null;
    try {
      payload = await response.json();
    } catch (err) {
      payload = null;
    }
    if (response.status === 401) {
      state.me = null;
      state.shellBuilt = false;
      state.data = null;
      renderLogin();
      throw new Error('Signed out');
    }
    if (!response.ok) {
      throw new Error((payload && payload.error) || 'Request failed (' + response.status + ')');
    }
    return payload;
  }

  async function mutate(path, method, body, okMessage) {
    try {
      await api(path, { method: method || 'POST', body: body === undefined ? {} : body });
      if (okMessage) toast(okMessage, false);
      await refreshOverview();
      return true;
    } catch (err) {
      if (err.message !== 'Signed out') toast(err.message, true);
      return false;
    }
  }

  // ---------------------------------------------------------------------------------------------
  // Rendering helpers
  // ---------------------------------------------------------------------------------------------

  function channelName(id) {
    var list = (state.resources && state.resources.channels) || [];
    for (var i = 0; i < list.length; i += 1) {
      if (list[i].id === id) return '# ' + list[i].name;
    }
    return 'Channel ' + id;
  }

  function roleName(id) {
    var list = (state.resources && state.resources.roles) || [];
    for (var i = 0; i < list.length; i += 1) {
      if (list[i].id === id) return '@' + list[i].name;
    }
    return 'Role ' + id;
  }

  function channelField(field, selected, noneLabel, required) {
    var res = state.resources;
    var cur = selected || '';
    if (!res || !res.available) {
      var placeholder = noneLabel && !required ? 'Channel ID (blank for none)' : 'Channel ID';
      return '<input type="text" inputmode="numeric" data-field="' + esc(field) + '" value="' + esc(cur) +
        '" placeholder="' + placeholder + '"' + (required ? ' required' : '') + '>';
    }
    var list = res.channels || [];
    var html = '<select data-field="' + esc(field) + '"' + (required && !noneLabel ? ' required' : '') + '>';
    if (noneLabel) {
      html += '<option value="">' + esc(noneLabel) + '</option>';
    } else {
      html += '<option value=""' + (cur === '' ? ' selected' : '') + ' disabled>Select a channel</option>';
    }
    var seen = cur === '';
    for (var i = 0; i < list.length; i += 1) {
      var ch = list[i];
      var sel = ch.id === cur ? ' selected' : '';
      if (ch.id === cur) seen = true;
      html += '<option value="' + esc(ch.id) + '"' + sel + '># ' + esc(ch.name) + ' (' + esc(ch.kind) + ')</option>';
    }
    if (!seen) {
      html += '<option value="' + esc(cur) + '" selected>Unknown channel (' + esc(cur) + ')</option>';
    }
    return html + '</select>';
  }

  function roleField(field) {
    var res = state.resources;
    if (!res || !res.available) {
      return '<input type="text" inputmode="numeric" data-field="' + esc(field) + '" placeholder="Role ID" required>';
    }
    var list = res.roles || [];
    var html = '<select data-field="' + esc(field) + '" required><option value="" selected disabled>Select a role</option>';
    for (var i = 0; i < list.length; i += 1) {
      var role = list[i];
      html += '<option value="' + esc(role.id) + '">@' + esc(role.name) + '</option>';
    }
    return html + '</select>';
  }

  function readForm(form) {
    var out = {};
    form.querySelectorAll('[data-field]').forEach(function (el) {
      var key = el.dataset.field;
      out[key] = el.type === 'checkbox' ? el.checked : el.value.trim();
    });
    return out;
  }

  function fillForm(selector, values) {
    var form = document.querySelector(selector);
    if (!form) return;
    Object.keys(values).forEach(function (key) {
      var el = form.querySelector('[data-field="' + key + '"]');
      if (!el) return;
      if (el.type === 'checkbox') {
        el.checked = !!values[key];
      } else {
        el.value = values[key] == null ? '' : String(values[key]);
      }
    });
    if (form.scrollIntoView) {
      form.scrollIntoView({ behavior: 'smooth', block: 'center' });
    }
  }

  function renderLogin(message) {
    state.shellBuilt = false;
    app.innerHTML =
      '<main class="login-wrap">' +
        '<section class="login-card">' +
          '<div class="brand-mark">R</div>' +
          '<h1>REXION Dashboard</h1>' +
          '<p class="muted">Sign in with Discord to configure the bot for servers where you have Manage Server.</p>' +
          (message ? '<p class="form-error">' + esc(message) + '</p>' : '') +
          '<a class="btn primary big" href="/auth/login">Sign in with Discord</a>' +
        '</section>' +
      '</main>';
  }

  function buildShell() {
    var me = state.me;
    var u = me.user;
    var display = u.global_name || u.username;
    var avatar = u.avatar
      ? '<img src="https://cdn.discordapp.com/avatars/' + esc(u.id) + '/' + esc(u.avatar) + '.png?size=64" alt="">'
      : '<span class="avatar-fallback">' + esc(display.slice(0, 1).toUpperCase()) + '</span>';
    var guildOptions = me.guilds.map(function (g) {
      return '<option value="' + esc(g.id) + '"' + (g.id === state.guildId ? ' selected' : '') + '>' + esc(g.name) + '</option>';
    }).join('');
    var tabs = [
      ['overview', 'Overview'],
      ['automod', 'AutoMod'],
      ['messages', 'Messages'],
      ['invites', 'Invites']
    ];
    app.innerHTML =
      '<header class="topbar">' +
        '<div class="brand"><span class="brand-mark small">R</span><span class="brand-name">REXION</span></div>' +
        '<div class="topbar-right">' +
          (me.guilds.length ? '<select id="guild-select" class="guild-select" aria-label="Server">' + guildOptions + '</select>' : '') +
          '<span class="user-chip">' + avatar + '<span>' + esc(display) + '</span></span>' +
          '<button type="button" class="btn ghost" data-action="logout">Sign out</button>' +
        '</div>' +
      '</header>' +
      '<nav class="tabs">' +
        tabs.map(function (t) {
          return '<button type="button" class="tab" data-action="tab" data-tab="' + t[0] + '">' + t[1] + '</button>';
        }).join('') +
      '</nav>' +
      '<main id="content"></main>';
    state.shellBuilt = true;
  }

  function renderContent() {
    if (!state.shellBuilt) buildShell();
    var select = document.getElementById('guild-select');
    if (select) select.value = state.guildId || '';
    document.querySelectorAll('.tab').forEach(function (btn) {
      btn.classList.toggle('active', btn.dataset.tab === state.tab);
    });
    var content = document.getElementById('content');
    if (!state.guildId || !state.data) {
      content.innerHTML =
        '<section class="section">' +
          '<div class="card empty">' +
            '<h2>No servers available</h2>' +
            '<p class="muted">Invite the bot to a Discord server where you have Manage Server, then reload this page.</p>' +
          '</div>' +
        '</section>';
      return;
    }
    if (state.tab === 'automod') {
      content.innerHTML = viewAutomod();
    } else if (state.tab === 'messages') {
      content.innerHTML = viewMessages();
    } else if (state.tab === 'invites') {
      content.innerHTML = viewInvites();
    } else {
      content.innerHTML = viewOverview();
    }
  }

  async function refreshOverview() {
    if (!state.guildId) {
      renderContent();
      return;
    }
    var overview = await api('/api/guilds/' + encodeURIComponent(state.guildId) + '/overview');
    var resources = null;
    try {
      resources = await api('/api/guilds/' + encodeURIComponent(state.guildId) + '/resources');
    } catch (err) {
      if (err.message === 'Signed out') return;
    }
    state.data = overview;
    state.resources = resources;
    renderContent();
  }

  async function loadGuild(id) {
    state.guildId = id;
    state.tab = 'overview';
    state.data = null;
    try {
      history.replaceState(null, '', '#g=' + encodeURIComponent(id));
    } catch (err) {
      /* hash updates are optional */
    }
    try {
      await refreshOverview();
    } catch (err) {
      if (err.message !== 'Signed out') toast(err.message, true);
    }
  }

  // ---------------------------------------------------------------------------------------------
  // Views
  // ---------------------------------------------------------------------------------------------

  function viewOverview() {
    var d = state.data;
    var s = d.settings;
    var modules = d.modules.map(function (m) {
      return '<label class="module-row">' +
        '<span class="module-text"><strong>' + esc(m.title) + '</strong>' +
        '<span class="muted">' + esc(m.description) + '</span></span>' +
        '<input type="checkbox" class="switch" data-change="module" data-module="' + esc(m.id) + '"' +
        (m.enabled ? ' checked' : '') + '>' +
      '</label>';
    }).join('');
    return '<section class="section">' +
      '<div class="section-head">' +
        '<div><h2>' + esc(d.guild.name) + '</h2>' +
        '<p class="muted">Server ID <span class="mono">' + esc(d.guild.id) + '</span></p></div>' +
      '</div>' +
      '<div class="card">' +
        '<h3>Modules</h3>' +
        '<p class="muted">Turn a feature module on or off for this server.</p>' +
        '<div class="module-list">' + modules + '</div>' +
      '</div>' +
      '<form class="card" data-form="settings">' +
        '<h3>Logging &amp; notifications</h3>' +
        '<div class="grid two">' +
          '<label class="field"><span>Moderation log channel</span>' + channelField('mod_log_channel', s.mod_log_channel, 'None') + '</label>' +
          '<label class="field"><span>Message log channel</span>' + channelField('message_log_channel', s.message_log_channel, 'None') + '</label>' +
          '<label class="field"><span>Member log channel</span>' + channelField('member_log_channel', s.member_log_channel, 'None') + '</label>' +
          '<label class="field"><span>Join / leave log channel</span>' + channelField('join_log_channel', s.join_log_channel, 'None') + '</label>' +
        '</div>' +
        '<label class="check-row"><input type="checkbox" data-field="dm_on_action"' + (s.dm_on_action ? ' checked' : '') + '>' +
          '<span>DM members when a moderation action is taken against them</span></label>' +
        '<div class="actions"><button class="btn primary" type="submit">Save settings</button></div>' +
      '</form>' +
    '</section>';
  }

  function viewAutomod() {
    var a = state.data.automod;
    var s = a.settings;
    var r = a.raid;
    var v = a.verification;

    var words = a.words.length
      ? '<div class="chips">' + a.words.map(function (w) {
          return '<span class="chip">' + esc(w.word) + (w.whole_word ? ' <em>whole word</em>' : '') +
            '<button type="button" class="chip-x" data-action="remove-word" data-word="' + esc(w.word) + '" title="Remove">&times;</button></span>';
        }).join('') + '</div>'
      : '<p class="muted">No blocked words yet.</p>';

    var exemptChannels = a.exempt_channels.length
      ? '<div class="chips">' + a.exempt_channels.map(function (id) {
          return '<span class="chip">' + esc(channelName(id)) +
            '<button type="button" class="chip-x" data-action="remove-exempt-channel" data-id="' + esc(id) + '" title="Remove">&times;</button></span>';
        }).join('') + '</div>'
      : '<p class="muted">No exempt channels yet.</p>';

    var exemptRoles = a.exempt_roles.length
      ? '<div class="chips">' + a.exempt_roles.map(function (id) {
          return '<span class="chip">' + esc(roleName(id)) +
            '<button type="button" class="chip-x" data-action="remove-exempt-role" data-id="' + esc(id) + '" title="Remove">&times;</button></span>';
        }).join('') + '</div>'
      : '<p class="muted">No exempt roles yet.</p>';

    var lockdown = r.lockdown_active
      ? '<p class="status warn">Lockdown is active' + (r.lockdown_until ? ' until ' + esc(r.lockdown_until) : '') + '.</p>' +
        '<div class="actions"><button type="button" class="btn danger" data-action="lift-lockdown">Lift lockdown</button></div>'
      : '<p class="status ok">No lockdown active.</p>';

    var verifyConfigured = v.enabled || v.role_id || v.channel_id || v.message_id;
    var verification = verifyConfigured
      ? '<p class="status ok">Verification panel ' + (v.enabled ? 'enabled' : 'disabled') +
        (v.role_id ? ' &middot; role ' + esc(roleName(v.role_id)) : '') +
        (v.channel_id ? ' &middot; ' + esc(channelName(v.channel_id)) : '') + '</p>' +
        '<div class="actions"><button type="button" class="btn danger" data-action="disable-verification">Disable verification</button></div>'
      : '<p class="muted">Verification is not configured. Use /automod verify in Discord to create the panel.</p>';

    var actionOptions = ['delete', 'timeout', 'warn'].map(function (x) {
      return '<option value="' + x + '"' + (s.action === x ? ' selected' : '') + '>' + x + '</option>';
    }).join('');

    return '<section class="section">' +
      '<div class="section-head"><div><h2>AutoMod &amp; Anti-Spam</h2>' +
      '<p class="muted">Filters, blocked words, exemptions and raid protection.</p></div></div>' +

      '<form class="card" data-form="automod">' +
        '<h3>Content filters</h3>' +
        '<div class="grid two">' +
          '<label class="check-row"><input type="checkbox" data-field="block_invites"' + (s.block_invites ? ' checked' : '') + '><span>Block Discord invites</span></label>' +
          '<label class="check-row"><input type="checkbox" data-field="block_links"' + (s.block_links ? ' checked' : '') + '><span>Block links</span></label>' +
          '<label class="check-row"><input type="checkbox" data-field="block_caps"' + (s.block_caps ? ' checked' : '') + '><span>Block excessive caps</span></label>' +
          '<label class="check-row"><input type="checkbox" data-field="block_duplicates"' + (s.block_duplicates ? ' checked' : '') + '><span>Block duplicate messages</span></label>' +
          '<label class="check-row"><input type="checkbox" data-field="spam_enabled"' + (s.spam_enabled ? ' checked' : '') + '><span>Enable spam detection</span></label>' +
        '</div>' +
        '<div class="grid three">' +
          '<label class="field"><span>Caps threshold (%)</span><input type="number" data-field="caps_percent" min="50" max="100" value="' + esc(s.caps_percent) + '"></label>' +
          '<label class="field"><span>Duplicate threshold</span><input type="number" data-field="duplicate_threshold" min="2" max="10" value="' + esc(s.duplicate_threshold) + '"></label>' +
          '<label class="field"><span>Mention limit (0 = off)</span><input type="number" data-field="mention_limit" min="0" max="50" value="' + esc(s.mention_limit) + '"></label>' +
          '<label class="field"><span>Spam messages per window</span><input type="number" data-field="spam_threshold" min="2" max="30" value="' + esc(s.spam_threshold) + '"></label>' +
          '<label class="field"><span>Spam window (seconds)</span><input type="number" data-field="spam_window_secs" min="2" max="60" value="' + esc(s.spam_window_secs) + '"></label>' +
          '<label class="field"><span>Timeout length (seconds)</span><input type="number" data-field="timeout_secs" min="1" max="2419200" value="' + esc(s.timeout_secs) + '"></label>' +
        '</div>' +
        '<label class="field"><span>Action on match</span><select data-field="action">' + actionOptions + '</select></label>' +
        '<div class="actions"><button class="btn primary" type="submit">Save filters</button></div>' +
      '</form>' +

      '<div class="card">' +
        '<div class="subhead"><h3>Blocked words &amp; phrases</h3>' +
          '<button type="button" class="btn danger small" data-action="clear-words">Clear all</button></div>' +
        '<form class="inline-form" data-form="add-word">' +
          '<input type="text" data-field="word" maxlength="100" placeholder="Word or phrase" required>' +
          '<label class="check-row"><input type="checkbox" data-field="whole_word"><span>Whole word only</span></label>' +
          '<button class="btn primary" type="submit">Add word</button>' +
        '</form>' +
        words +
      '</div>' +

      '<div class="grid two">' +
        '<div class="card">' +
          '<h3>Exempt channels</h3>' +
          '<p class="muted">Messages in these channels skip every filter.</p>' +
          '<form class="inline-form" data-form="add-exempt-channel">' +
            channelField('channel_id', '', null, true) +
            '<button class="btn primary" type="submit">Add channel</button>' +
          '</form>' +
          exemptChannels +
        '</div>' +
        '<div class="card">' +
          '<h3>Exempt roles</h3>' +
          '<p class="muted">Members with these roles skip every filter.</p>' +
          '<form class="inline-form" data-form="add-exempt-role">' +
            roleField('role_id') +
            '<button class="btn primary" type="submit">Add role</button>' +
          '</form>' +
          exemptRoles +
        '</div>' +
      '</div>' +

      '<div class="grid two">' +
        '<form class="card" data-form="raid">' +
          '<h3>Raid protection</h3>' +
          lockdown +
          '<label class="check-row"><input type="checkbox" data-field="enabled"' + (r.enabled ? ' checked' : '') + '><span>Enable raid detection</span></label>' +
          '<div class="grid two">' +
            '<label class="field"><span>Joins that trigger a raid</span><input type="number" data-field="join_threshold" min="3" max="200" value="' + esc(r.join_threshold) + '"></label>' +
            '<label class="field"><span>Window (seconds)</span><input type="number" data-field="window_secs" min="10" max="600" value="' + esc(r.window_secs) + '"></label>' +
            '<label class="field"><span>Minimum account age (hours)</span><input type="number" data-field="min_account_age_hours" min="0" max="8760" value="' + esc(r.min_account_age_hours) + '"></label>' +
            '<label class="field"><span>Lockdown duration (minutes)</span><input type="number" data-field="lock_minutes" min="1" max="1440" value="' + esc(r.lock_minutes) + '"></label>' +
          '</div>' +
          '<div class="actions"><button class="btn primary" type="submit">Save raid settings</button></div>' +
        '</form>' +
        '<div class="card">' +
          '<h3>Verification</h3>' +
          verification +
        '</div>' +
      '</div>' +
    '</section>';
  }

  function viewMessages() {
    var m = state.data.messages;
    var s = m.settings;

    var savedRows = m.saved.length
      ? m.saved.map(function (row) {
          return '<tr>' +
            '<td class="mono">' + esc(row.name) + '</td>' +
            '<td>' + (row.title ? esc(row.title) : '<span class="muted">(no title)</span>') + '</td>' +
            '<td class="cell-preview">' + esc(row.body) + '</td>' +
            '<td><span class="swatch" style="background:' + esc(row.color) + '"></span><span class="mono">' + esc(row.color) + '</span></td>' +
            '<td class="cell-actions">' +
              '<button type="button" class="btn small" data-action="edit-saved" data-name="' + esc(row.name) + '">Edit</button>' +
              '<button type="button" class="btn danger small" data-action="delete-saved" data-name="' + esc(row.name) + '">Delete</button>' +
            '</td>' +
          '</tr>';
        }).join('')
      : '<tr><td colspan="5" class="muted">No saved messages yet.</td></tr>';

    var arRows = m.auto_responses.length
      ? m.auto_responses.map(function (row) {
          return '<tr>' +
            '<td class="mono">' + esc(row.trigger) + '</td>' +
            '<td>' + esc(row.match_mode) + '</td>' +
            '<td class="cell-preview">' + esc(row.response) + '</td>' +
            '<td>' + (row.delete_trigger ? 'Yes' : 'No') + '</td>' +
            '<td class="cell-actions">' +
              '<button type="button" class="btn small" data-action="edit-ar" data-trigger="' + esc(row.trigger) + '">Edit</button>' +
              '<button type="button" class="btn danger small" data-action="delete-ar" data-trigger="' + esc(row.trigger) + '">Delete</button>' +
            '</td>' +
          '</tr>';
        }).join('')
      : '<tr><td colspan="5" class="muted">No auto-responses yet.</td></tr>';

    var ccRows = m.custom_commands.length
      ? m.custom_commands.map(function (row) {
          return '<tr>' +
            '<td class="mono">' + esc(row.name) + '</td>' +
            '<td class="cell-preview">' + esc(row.response) + '</td>' +
            '<td>' + (row.embed_title ? esc(row.embed_title) : '<span class="muted">plain text</span>') + '</td>' +
            '<td>' + (row.delete_trigger ? 'Yes' : 'No') + '</td>' +
            '<td class="num">' + esc(row.uses) + '</td>' +
            '<td class="cell-actions">' +
              '<button type="button" class="btn small" data-action="edit-cc" data-name="' + esc(row.name) + '">Edit</button>' +
              '<button type="button" class="btn danger small" data-action="delete-cc" data-name="' + esc(row.name) + '">Delete</button>' +
            '</td>' +
          '</tr>';
        }).join('')
      : '<tr><td colspan="6" class="muted">No custom commands yet.</td></tr>';

    var annRows = m.announcements.length
      ? m.announcements.map(function (row) {
          return '<tr>' +
            '<td class="mono">#' + esc(row.id) + '</td>' +
            '<td>' + esc(channelName(row.channel_id)) + '</td>' +
            '<td class="cell-preview">' + esc(row.content) + '</td>' +
            '<td class="mono">' + esc(row.run_at) + '</td>' +
            '<td class="cell-actions">' +
              '<button type="button" class="btn danger small" data-action="cancel-announcement" data-id="' + esc(row.id) + '">Cancel</button>' +
            '</td>' +
          '</tr>';
        }).join('')
      : '<tr><td colspan="5" class="muted">No pending announcements.</td></tr>';

    var matchOptions = ['contains', 'exact', 'starts'].map(function (mode) {
      return '<option value="' + mode + '">' + mode + '</option>';
    }).join('');

    return '<section class="section">' +
      '<div class="section-head"><div><h2>Custom Messages</h2>' +
      '<p class="muted">Saved embeds, auto-responses, prefix commands and scheduled announcements.</p></div></div>' +

      '<form class="card" data-form="message-settings">' +
        '<h3>Message settings</h3>' +
        '<div class="grid three">' +
          '<label class="field"><span>Command prefix (1-3 characters)</span>' +
            '<input type="text" data-field="command_prefix" maxlength="3" value="' + esc(s.command_prefix) + '" required></label>' +
        '</div>' +
        '<div class="grid two">' +
          '<label class="check-row"><input type="checkbox" data-field="custom_commands_enabled"' + (s.custom_commands_enabled ? ' checked' : '') + '><span>Enable custom commands</span></label>' +
          '<label class="check-row"><input type="checkbox" data-field="auto_responses_enabled"' + (s.auto_responses_enabled ? ' checked' : '') + '><span>Enable auto-responses</span></label>' +
        '</div>' +
        '<div class="actions"><button class="btn primary" type="submit">Save message settings</button></div>' +
      '</form>' +

      '<div class="card">' +
        '<h3>Saved messages</h3>' +
        '<div class="table-wrap"><table><thead><tr><th>Name</th><th>Title</th><th>Body</th><th>Color</th><th></th></tr></thead>' +
        '<tbody>' + savedRows + '</tbody></table></div>' +
        '<form class="card" data-form="save-saved" style="background:var(--panel-2)">' +
          '<h3>Add or update saved message</h3>' +
          '<div class="grid two">' +
            '<label class="field"><span>Name (letters, numbers, - and _)</span><input type="text" data-field="name" maxlength="32" required></label>' +
            '<label class="field"><span>Color (#RRGGBB or name, default purple)</span><input type="text" data-field="color" maxlength="16" placeholder="#8B5CF6"></label>' +
          '</div>' +
          '<label class="field"><span>Embed title (optional)</span><input type="text" data-field="title" maxlength="256"></label>' +
          '<label class="field"><span>Body</span><textarea data-field="body" maxlength="4000" required></textarea></label>' +
          '<div class="actions"><button class="btn primary" type="submit">Save message</button></div>' +
        '</form>' +
      '</div>' +

      '<div class="card">' +
        '<h3>Auto-responses</h3>' +
        '<div class="table-wrap"><table><thead><tr><th>Trigger</th><th>Match</th><th>Response</th><th>Deletes trigger</th><th></th></tr></thead>' +
        '<tbody>' + arRows + '</tbody></table></div>' +
        '<form class="card" data-form="save-ar" style="background:var(--panel-2)">' +
          '<h3>Add or update auto-response</h3>' +
          '<div class="grid two">' +
            '<label class="field"><span>Trigger</span><input type="text" data-field="trigger" maxlength="100" required></label>' +
            '<label class="field"><span>Match mode</span><select data-field="match_mode">' + matchOptions + '</select></label>' +
          '</div>' +
          '<label class="field"><span>Response</span><textarea data-field="response" maxlength="1500" required></textarea></label>' +
          '<label class="check-row"><input type="checkbox" data-field="delete_trigger"><span>Delete the message that triggered the reply</span></label>' +
          '<div class="actions"><button class="btn primary" type="submit">Save auto-response</button></div>' +
        '</form>' +
      '</div>' +

      '<div class="card">' +
        '<h3>Custom commands</h3>' +
        '<div class="table-wrap"><table><thead><tr><th>Name</th><th>Response</th><th>Embed title</th><th>Deletes trigger</th><th class="num">Uses</th><th></th></tr></thead>' +
        '<tbody>' + ccRows + '</tbody></table></div>' +
        '<form class="card" data-form="save-cc" style="background:var(--panel-2)">' +
          '<h3>Add or update custom command</h3>' +
          '<div class="grid two">' +
            '<label class="field"><span>Name (typed after the prefix)</span><input type="text" data-field="name" maxlength="32" required></label>' +
            '<label class="field"><span>Embed title (optional, blank for plain text)</span><input type="text" data-field="embed_title" maxlength="256"></label>' +
          '</div>' +
          '<label class="field"><span>Response</span><textarea data-field="response" maxlength="1500" required></textarea></label>' +
          '<label class="check-row"><input type="checkbox" data-field="delete_trigger"><span>Delete the command message after replying</span></label>' +
          '<div class="actions"><button class="btn primary" type="submit">Save custom command</button></div>' +
        '</form>' +
      '</div>' +

      '<div class="card">' +
        '<h3>Scheduled announcements</h3>' +
        '<div class="table-wrap"><table><thead><tr><th>ID</th><th>Channel</th><th>Content</th><th>Posts at (UTC)</th><th></th></tr></thead>' +
        '<tbody>' + annRows + '</tbody></table></div>' +
        '<form class="card" data-form="create-announcement" style="background:var(--panel-2)">' +
          '<h3>Schedule an announcement</h3>' +
          '<div class="grid two">' +
            '<label class="field"><span>Channel</span>' + channelField('channel_id', '', null, true) + '</label>' +
            '<label class="field"><span>Delay from now (e.g. 30m, 2h, 1d)</span><input type="text" data-field="delay" maxlength="32" placeholder="30m" required></label>' +
          '</div>' +
          '<label class="field"><span>Message</span><textarea data-field="content" maxlength="2000" required></textarea></label>' +
          '<div class="actions"><button class="btn primary" type="submit">Schedule announcement</button></div>' +
        '</form>' +
      '</div>' +
    '</section>';
  }

  function viewInvites() {
    var inv = state.data.invites;
    var boardRows = inv.leaderboard.length
      ? inv.leaderboard.map(function (row) {
          return '<tr>' +
            '<td class="mono">' + esc(row.user_id) + '</td>' +
            '<td class="num">' + esc(row.joins) + '</td>' +
            '<td class="num">' + esc(row.leaves) + '</td>' +
            '<td class="num">' + esc(row.current) + '</td>' +
          '</tr>';
        }).join('')
      : '<tr><td colspan="4" class="muted">No invites recorded yet.</td></tr>';

    var recentRows = inv.recent.length
      ? inv.recent.map(function (row) {
          return '<tr>' +
            '<td class="mono">' + esc(row.user_id) + '</td>' +
            '<td class="mono">' + esc(row.inviter_id) + '</td>' +
            '<td class="mono">' + esc(row.code) + '</td>' +
            '<td class="mono">' + esc(row.joined_at) + '</td>' +
            '<td><span class="pill ' + (row.active ? 'ok' : 'off') + '">' + (row.active ? 'In server' : 'Left') + '</span></td>' +
          '</tr>';
        }).join('')
      : '<tr><td colspan="5" class="muted">No tracked joins yet.</td></tr>';

    return '<section class="section">' +
      '<div class="section-head"><div><h2>Invite Tracker</h2>' +
      '<p class="muted">Read-only view of invite attribution for this server.</p></div></div>' +
      '<div class="card">' +
        '<h3>Leaderboard</h3>' +
        '<div class="table-wrap"><table><thead><tr><th>Inviter user ID</th><th class="num">Joins</th><th class="num">Leaves</th><th class="num">Current</th></tr></thead>' +
        '<tbody>' + boardRows + '</tbody></table></div>' +
      '</div>' +
      '<div class="card">' +
        '<h3>Recent joins</h3>' +
        '<div class="table-wrap"><table><thead><tr><th>Member user ID</th><th>Inviter user ID</th><th>Code</th><th>Joined at (UTC)</th><th>Status</th></tr></thead>' +
        '<tbody>' + recentRows + '</tbody></table></div>' +
      '</div>' +
    '</section>';
  }

  // ---------------------------------------------------------------------------------------------
  // Actions
  // ---------------------------------------------------------------------------------------------

  async function handleForm(form) {
    var kind = form.dataset.form;
    var v = readForm(form);
    var base = '/api/guilds/' + encodeURIComponent(state.guildId);
    if (kind === 'settings') {
      await mutate(base + '/settings', 'PATCH', {
        dm_on_action: !!v.dm_on_action,
        mod_log_channel: v.mod_log_channel || null,
        message_log_channel: v.message_log_channel || null,
        member_log_channel: v.member_log_channel || null,
        join_log_channel: v.join_log_channel || null
      }, 'Settings saved.');
    } else if (kind === 'automod') {
      await mutate(base + '/automod', 'PATCH', {
        block_invites: !!v.block_invites,
        block_links: !!v.block_links,
        block_caps: !!v.block_caps,
        caps_percent: Number(v.caps_percent),
        block_duplicates: !!v.block_duplicates,
        duplicate_threshold: Number(v.duplicate_threshold),
        mention_limit: Number(v.mention_limit),
        spam_enabled: !!v.spam_enabled,
        spam_threshold: Number(v.spam_threshold),
        spam_window_secs: Number(v.spam_window_secs),
        action: v.action,
        timeout_secs: Number(v.timeout_secs)
      }, 'AutoMod settings saved.');
    } else if (kind === 'add-word') {
      await mutate(base + '/automod/words', 'POST', { word: v.word, whole_word: !!v.whole_word }, 'Blocked word saved.');
    } else if (kind === 'add-exempt-channel') {
      await mutate(base + '/automod/exempt-channels', 'POST', { channel_id: v.channel_id }, 'Channel exemption added.');
    } else if (kind === 'add-exempt-role') {
      await mutate(base + '/automod/exempt-roles', 'POST', { role_id: v.role_id }, 'Role exemption added.');
    } else if (kind === 'raid') {
      await mutate(base + '/automod/raid', 'PATCH', {
        enabled: !!v.enabled,
        join_threshold: Number(v.join_threshold),
        window_secs: Number(v.window_secs),
        min_account_age_hours: Number(v.min_account_age_hours),
        lock_minutes: Number(v.lock_minutes)
      }, 'Raid protection saved.');
    } else if (kind === 'message-settings') {
      await mutate(base + '/messages/settings', 'PATCH', {
        command_prefix: v.command_prefix,
        custom_commands_enabled: !!v.custom_commands_enabled,
        auto_responses_enabled: !!v.auto_responses_enabled
      }, 'Message settings saved.');
    } else if (kind === 'save-saved') {
      await mutate(base + '/messages/saved', 'POST', {
        name: v.name,
        title: v.title,
        body: v.body,
        color: v.color || null
      }, 'Saved message stored.');
    } else if (kind === 'save-ar') {
      await mutate(base + '/messages/auto-responses', 'POST', {
        trigger: v.trigger,
        match_mode: v.match_mode,
        response: v.response,
        delete_trigger: !!v.delete_trigger
      }, 'Auto-response saved.');
    } else if (kind === 'save-cc') {
      await mutate(base + '/messages/custom-commands', 'POST', {
        name: v.name,
        response: v.response,
        embed_title: v.embed_title || null,
        delete_trigger: !!v.delete_trigger
      }, 'Custom command saved.');
    } else if (kind === 'create-announcement') {
      await mutate(base + '/messages/announcements', 'POST', {
        channel_id: v.channel_id,
        content: v.content,
        delay: v.delay
      }, 'Announcement scheduled.');
    } else {
      toast('Unknown form.', true);
    }
  }

  function fillSaved(name) {
    var rows = state.data.messages.saved || [];
    var row = rows.find(function (r) { return r.name === name; });
    if (!row) return;
    fillForm('form[data-form="save-saved"]', {
      name: row.name,
      title: row.title,
      body: row.body,
      color: row.color
    });
  }

  function fillAutoResponse(trigger) {
    var rows = state.data.messages.auto_responses || [];
    var row = rows.find(function (r) { return r.trigger === trigger; });
    if (!row) return;
    fillForm('form[data-form="save-ar"]', {
      trigger: row.trigger,
      match_mode: row.match_mode,
      response: row.response,
      delete_trigger: row.delete_trigger
    });
  }

  function fillCustomCommand(name) {
    var rows = state.data.messages.custom_commands || [];
    var row = rows.find(function (r) { return r.name === name; });
    if (!row) return;
    fillForm('form[data-form="save-cc"]', {
      name: row.name,
      response: row.response,
      embed_title: row.embed_title || '',
      delete_trigger: row.delete_trigger
    });
  }

  async function handleAction(action, btn) {
    var base = '/api/guilds/' + encodeURIComponent(state.guildId);
    if (action === 'tab') {
      state.tab = btn.dataset.tab || 'overview';
      renderContent();
      if (window.scrollTo) window.scrollTo({ top: 0 });
    } else if (action === 'logout') {
      try {
        await api('/auth/logout', { method: 'POST', body: {} });
      } catch (err) {
        /* session is gone either way */
      }
      state.me = null;
      state.shellBuilt = false;
      state.data = null;
      window.location.href = '/';
    } else if (action === 'clear-words') {
      var count = state.data ? state.data.automod.words.length : 0;
      if (!count) {
        toast('There are no blocked words to clear.', true);
      } else if (window.confirm('Remove all ' + count + ' blocked words?')) {
        await mutate(base + '/automod/words/clear', 'POST', {}, 'Blocked words cleared.');
      }
    } else if (action === 'remove-word') {
      await mutate(base + '/automod/words/delete', 'POST', { word: btn.dataset.word }, 'Blocked word removed.');
    } else if (action === 'remove-exempt-channel') {
      await mutate(base + '/automod/exempt-channels/delete', 'POST', { channel_id: btn.dataset.id }, 'Channel exemption removed.');
    } else if (action === 'remove-exempt-role') {
      await mutate(base + '/automod/exempt-roles/delete', 'POST', { role_id: btn.dataset.id }, 'Role exemption removed.');
    } else if (action === 'lift-lockdown') {
      if (window.confirm('Lift the active lockdown now?')) {
        await mutate(base + '/automod/raid/unlock', 'POST', {}, 'Lockdown lifted.');
      }
    } else if (action === 'disable-verification') {
      if (window.confirm('Disable verification and remove the panel?')) {
        await mutate(base + '/automod/verification/disable', 'POST', {}, 'Verification panel disabled.');
      }
    } else if (action === 'edit-saved') {
      fillSaved(btn.dataset.name);
    } else if (action === 'delete-saved') {
      if (window.confirm('Delete saved message "' + btn.dataset.name + '"?')) {
        await mutate(base + '/messages/saved/' + encodeURIComponent(btn.dataset.name), 'DELETE', undefined, 'Saved message deleted.');
      }
    } else if (action === 'edit-ar') {
      fillAutoResponse(btn.dataset.trigger);
    } else if (action === 'delete-ar') {
      if (window.confirm('Delete the auto-response for "' + btn.dataset.trigger + '"?')) {
        await mutate(base + '/messages/auto-responses/delete', 'POST', { trigger: btn.dataset.trigger }, 'Auto-response deleted.');
      }
    } else if (action === 'edit-cc') {
      fillCustomCommand(btn.dataset.name);
    } else if (action === 'delete-cc') {
      if (window.confirm('Delete custom command "' + btn.dataset.name + '"?')) {
        await mutate(base + '/messages/custom-commands/' + encodeURIComponent(btn.dataset.name), 'DELETE', undefined, 'Custom command deleted.');
      }
    } else if (action === 'cancel-announcement') {
      if (window.confirm('Cancel announcement #' + btn.dataset.id + '?')) {
        await mutate(base + '/messages/announcements/' + encodeURIComponent(btn.dataset.id) + '/cancel', 'POST', {}, 'Announcement cancelled.');
      }
    }
  }

  // ---------------------------------------------------------------------------------------------
  // Event wiring (delegated on the persistent #app root)
  // ---------------------------------------------------------------------------------------------

  app.addEventListener('submit', function (event) {
    var form = event.target.closest ? event.target.closest('form[data-form]') : null;
    if (!form) return;
    event.preventDefault();
    handleForm(form);
  });

  app.addEventListener('click', function (event) {
    var btn = event.target.closest ? event.target.closest('[data-action]') : null;
    if (!btn) return;
    event.preventDefault();
    handleAction(btn.dataset.action, btn);
  });

  app.addEventListener('change', async function (event) {
    var el = event.target;
    if (!el || !el.dataset) return;
    if (el.id === 'guild-select') {
      loadGuild(el.value);
    } else if (el.dataset.change === 'module') {
      var enabled = !!el.checked;
      var moduleId = el.dataset.module;
      el.disabled = true;
      await mutate(
        '/api/guilds/' + encodeURIComponent(state.guildId) + '/modules/' + encodeURIComponent(moduleId),
        'POST',
        { enabled: enabled },
        'Module ' + moduleId + (enabled ? ' enabled.' : ' disabled.')
      );
    }
  });

  // ---------------------------------------------------------------------------------------------
  // Boot
  // ---------------------------------------------------------------------------------------------

  async function boot() {
    var params = new URLSearchParams(window.location.search);
    var loginMessage = '';
    if (params.get('auth') === 'error') {
      loginMessage = 'Discord sign-in did not complete. Please try again.';
      try {
        history.replaceState(null, '', '/');
      } catch (err) {
        /* ignore */
      }
    }
    try {
      state.me = await api('/api/me');
    } catch (err) {
      if (err.message === 'Signed out') {
        if (loginMessage) renderLogin(loginMessage);
      } else {
        renderLogin(err.message);
      }
      return;
    }
    var me = state.me;
    if (!me.guilds || !me.guilds.length) {
      state.guildId = null;
      state.data = null;
      renderContent();
      return;
    }
    var fromHash = window.location.hash.indexOf('#g=') === 0 ? decodeURIComponent(window.location.hash.slice(3)) : '';
    var match = me.guilds.some(function (g) { return g.id === fromHash; });
    state.guildId = match ? fromHash : me.guilds[0].id;
    try {
      await refreshOverview();
    } catch (err) {
      if (err.message !== 'Signed out') toast(err.message, true);
    }
  }

  boot();
})();
