const invoke = window.__TAURI__.core.invoke

const mappingMeta = [
  ['task_started', '任务开始', '进入运行状态'],
  ['task_completed', '任务完成 / 回合结束', '当前回合结束'],
  ['question_pending', '待答问题', '在气泡中填写回答'],
  ['approval_pending', '待审批', '允许一次或拒绝'],
  ['agent_error', '任务异常', '执行失败或中断'],
  ['background_job_completed', '后台任务完成', '后台作业已结束'],
]

let settings
let statusTimer

const byId = id => document.getElementById(id)

function option(value, label, selected) {
  const node = document.createElement('option')
  node.value = value
  node.textContent = label
  node.selected = selected
  return node
}

function sessionLabel(session) {
  const title = session.title || (session.blank ? '空白会话' : '未命名会话')
  const path = session.cwd ? ` · ${session.cwd}` : ''
  const source = session.session_id.startsWith('oc:') ? '' : '[DSH Web] '
  return `${session.running ? '● ' : ''}${source}${title}${path}`
}

function renderBindings() {
  const host = byId('pet-bindings')
  host.replaceChildren()
  for (const pet of settings.pets) {
    const row = document.createElement('div')
    row.className = 'binding-row'
    const label = document.createElement('label')
    label.className = 'binding-label'
    label.htmlFor = 'scope-' + pet.pet_id
    label.innerHTML = `<strong>桌宠 ${pet.pet_id}</strong><small>新会话自动加入监听</small>`
    const controls = document.createElement('div')
    const select = document.createElement('select')
    select.dataset.petId = String(pet.pet_id)
    select.id = label.htmlFor
    select.append(option('', '全部会话 · 双端并行', true),
      option('source:opencode', '仅 OpenCode'), option('source:dsh', '仅 DSH Web'))
    const pin = (id, title) => {
      select.querySelector('[data-pin]')?.remove()
      const choice = option(id, title, true)
      choice.dataset.pin = ''
      select.append(choice)
      select.value = id
    }
    if (pet.session_id) {
      if (pet.session_id.startsWith('source:')) select.value = pet.session_id
      else pin(pet.session_id, '已指定 · ' + pet.session_id)
    }
    const details = document.createElement('details')
    details.className = 'session-search'
    const summary = document.createElement('summary')
    summary.textContent = '查找指定会话'
    const search = document.createElement('input')
    search.type = 'search'
    search.placeholder = '搜索标题、工作目录或会话编号'
    search.setAttribute('aria-label', search.placeholder)
    const results = document.createElement('div')
    let list = []
    const filter = () => {
      const term = search.value.trim().toLowerCase()
      results.replaceChildren()
      const matches = list.filter(s => !term || (sessionLabel(s) + ' ' + s.session_id).toLowerCase().includes(term))
      if (!matches.length) results.textContent = '没有匹配的会话'
      for (const session of matches.slice(0, 6)) {
        const button = document.createElement('button')
        button.type = 'button'
        button.title = sessionLabel(session) + ' · ' + session.session_id
        button.textContent = sessionLabel(session)
        button.onclick = () => {
          pin(session.session_id, sessionLabel(session))
          details.open = false
        }
        results.append(button)
      }
    }
    search.oninput = filter
    details.ontoggle = async () => {
      if (!details.open) return
      search.focus()
      results.textContent = '读取会话中…'
      const [oc, web] = await Promise.allSettled([
        invoke('opencode_sessions'),
        byId('dsh-enabled').checked ? invoke('list_sessions', {
          address: byId('address').value.trim(), webToken: byId('web-token').value.trim() || null
        }) : []
      ])
      list = [...(oc.value || []), ...(web.value || [])].filter(s => !s.blank)
        .sort((a,b) => Number(b.running)-Number(a.running) || b.updated_at-a.updated_at)
      filter()
    }
    details.append(summary, search, results)
    controls.append(select, details)
    row.append(label, controls)
    host.append(row)
  }
}

function renderMappings() {
  const host = byId('mapping-list')
  host.replaceChildren()
  for (const [key, label, source] of mappingMeta) {
    const row = document.createElement('div')
    row.className = 'mapping-row'
    const text = document.createElement('div')
    text.className = 'mapping-label'
    text.innerHTML = `<strong>${label}</strong><small>${source}</small>`
    const select = document.createElement('select')
    select.dataset.mapping = key
    for (const animation of settings.animations) {
      select.append(option(animation, animation, animation === settings.event_mappings[key]))
    }
    row.append(text, select)
    host.append(row)
  }
}

async function refreshSessions() {
  const button = byId('refresh-button')
  const feedback = byId('connection-feedback')
  button.disabled = true
  feedback.className = ''
  feedback.textContent = '正在连接并读取会话…'
  try {
    const sessions = await invoke('list_sessions', {
      address: byId('address').value.trim(),
      webToken: byId('web-token').value.trim() || null,
    })
    feedback.className = 'success'
    feedback.textContent = `连接成功，发现 ${sessions.length} 个会话`
  } catch (error) {
    feedback.className = 'error'
    feedback.textContent = String(error)
  } finally {
    button.disabled = false
  }
}

async function pollStatus() {
  try {
    const oc = await invoke('opencode_status')
    byId('oc-dot').className = 'status-dot' + (oc.connected ? ' connected' : oc.error ? ' error' : '')
    byId('oc-label').textContent = 'OpenCode · ' + (oc.connected ? '监听中' : oc.error ? '连接异常' : oc.paired ? '连接中' : '未配对')
    byId('oc-detail').textContent = oc.error || (oc.paired ? `${oc.address} · ${oc.running} 运行中 · ${oc.count} 个会话` : '支持本机 2.x 服务')
    byId('oc-forget').hidden = !oc.paired
    byId('oc-pair').textContent = oc.paired ? '重新配对' : '自动配对'

    const status = await invoke('get_dsh_status')
    const dot = byId('status-dot')
    const label = byId('status-label')
    const detail = byId('status-detail')
    dot.className = 'status-dot'
    if (!settings.dsh_enabled) {
      label.textContent = 'DSH Web · 已关闭'
      detail.textContent = '未监听 Web 服务'
    } else if (status.mux_connected && status.host_connected) {
      dot.classList.add('connected')
      label.textContent = 'DSH Web · 监听中'
      detail.textContent = `${status.running} 运行中 · ${status.session_count} 个会话`
    } else if (status.last_error) {
      dot.classList.add('error')
      label.textContent = 'DSH Web · 重连中'
      detail.textContent = status.last_error
    } else {
      label.textContent = 'DSH Web · 连接中'
      detail.textContent = status.address || '等待 DSH 事件流'
    }
  } catch {
    // 窗口关闭过程中轮询失败，无需覆盖最后一次可用状态。
  }
}

async function pair(mode) {
  const link = byId('oc-link')
  const feedback = byId('oc-feedback')
  const buttons = ['oc-pair', 'oc-forget', 'oc-connect'].map(byId)
  buttons.forEach(button => { button.disabled = true })
  feedback.className = ''
  feedback.textContent = '正在处理…'
  try {
    if (mode === 'forget') {
      await invoke('disconnect_opencode')
      feedback.textContent = '已断开连接，已移除本机配对凭据'
    } else {
      if (mode === 'link' && !link.value.trim()) throw new Error('请输入配对链接')
      const count = await invoke('pair_opencode', { link: mode === 'link' ? link.value.trim() : null })
      feedback.textContent = `配对成功，已验证事件流和 ${count} 个会话`
    }
    feedback.className = 'success'
    await pollStatus()
  } catch (error) {
    feedback.className = 'error'
    feedback.textContent = String(error)
  } finally {
    link.value = ''
    buttons.forEach(button => { button.disabled = false })
  }
}

async function save() {
  const button = byId('save-button')
  const state = byId('save-state')
  button.disabled = true
  state.textContent = '正在保存…'
  const eventMappings = {}
  document.querySelectorAll('[data-mapping]').forEach(select => {
    eventMappings[select.dataset.mapping] = select.value
  })
  const petSessions = [...document.querySelectorAll('[data-pet-id]')].map(select => ({
    pet_id: Number(select.dataset.petId),
    session_id: select.value || null,
  }))
  const update = {
    dsh_enabled: byId('dsh-enabled').checked,
    address: byId('address').value.trim(),
    web_token: byId('web-token').value.trim() || null,
    pet_sessions: petSessions,
    event_mappings: eventMappings,
    random_actions: {
      min_seconds: Number(byId('random-min').value),
      max_seconds: Number(byId('random-max').value),
    },
  }
  try {
    await invoke('save_settings', { update })
    settings.dsh_enabled = update.dsh_enabled
    await pollStatus()
    settings.address = update.address
    settings.web_token = update.web_token
    settings.event_mappings = update.event_mappings
    settings.random_actions = update.random_actions
    settings.pets.forEach(pet => {
      pet.session_id = petSessions.find(item => item.pet_id === pet.pet_id)?.session_id || null
    })
    state.textContent = '已保存并应用'
    setTimeout(() => { state.textContent = '' }, 2400)
  } catch (error) {
    state.textContent = String(error)
  } finally {
    button.disabled = false
  }
}

async function init() {
  settings = await invoke('get_settings')
  byId('dsh-enabled').checked = settings.dsh_enabled
  byId('dsh-fields').hidden = !settings.dsh_enabled
  byId('dsh-enabled').onchange = () => {
    byId('dsh-fields').hidden = !byId('dsh-enabled').checked
  }
  byId('oc-manual').onclick = () => {
    const row = byId('oc-link-row')
    row.hidden = !row.hidden
    byId('oc-manual').setAttribute('aria-expanded', String(!row.hidden))
    if (!row.hidden) byId('oc-link').focus()
  }
  byId('oc-pair').onclick = () => pair('auto')
  byId('oc-connect').onclick = () => pair('link')
  byId('oc-forget').onclick = () => pair('forget')
  byId('address').value = settings.address
  byId('web-token').value = settings.web_token || ''
  byId('random-min').value = settings.random_actions.min_seconds
  byId('random-max').value = settings.random_actions.max_seconds
  renderBindings()
  renderMappings()
  byId('refresh-button').addEventListener('click', refreshSessions)
  byId('save-button').addEventListener('click', save)
  await pollStatus()
  statusTimer = setInterval(pollStatus, 1800)
}

window.addEventListener('beforeunload', () => clearInterval(statusTimer))
init().catch(error => { byId('save-state').textContent = String(error) })
