const invoke = window.__TAURI__.core.invoke
const params = new URLSearchParams(location.search)
const petId = Number(params.get('pet'))
let dismissTimer
let payload
let currentQuestionIndex = 0
let revision = 0
const drafts = new Map()
const savedAnswers = new Map()

const eventNames = {
  task_started: '任务开始',
  task_completed: '任务完成',
  question_pending: '待答问题',
  approval_pending: '待审批',
  agent_error: '执行异常',
  background_job_completed: '后台任务',
  session_binding: '监听范围',
}

const fillerBodies = new Set([
  '我开始认真处理啦',
  '这一回合已经完成',
  '正在处理任务',
  '请回答问题',
  '此请求只允许本次执行',
])

const byId = id => document.getElementById(id)

async function dismissBubble(serial = payload?.serial, rotate = false) {
  if (!serial || serial !== payload?.serial) return
  clearTimeout(dismissTimer)
  try {
    await invoke('dismiss_bubble', { petId, serial, rotate })
  } catch (error) {
    byId('feedback').textContent = String(error)
  }
}

function choiceInput(question, option, index, answer) {
  const label = document.createElement('label')
  label.className = 'choice'
  const input = document.createElement('input')
  input.type = question.multi_select ? 'checkbox' : 'radio'
  input.name = `question-${question.id}`
  input.value = question.field?.options?.[index]?.value ?? option.label
  input.id = `q-${question.id}-${index}`
  input.checked = answer.selected.includes(input.value)
  const text = document.createElement('span')
  text.textContent = option.label
  if (option.description) {
    const detail = document.createElement('small')
    detail.textContent = option.description
    text.append(detail)
  }
  label.append(input, text)
  return label
}

function renderQuestion(question, answer) {
  const fieldset = document.createElement('fieldset')
  fieldset.className = 'question question-enter'
  fieldset.dataset.questionId = question.id
  fieldset.dataset.multi = String(question.multi_select)

  if (question.header) {
    const header = document.createElement('p')
    header.className = 'question-header'
    header.textContent = question.header
    fieldset.append(header)
  }

  const legend = document.createElement('legend')
  legend.textContent = question.question
  fieldset.append(legend)

  if (question.detail) {
    const detail = document.createElement('p')
    detail.className = 'question-detail'
    detail.textContent = question.detail
    fieldset.append(detail)
  }

  question.options.forEach((item, index) => {
    fieldset.append(choiceInput(question, item, index, answer))
  })

  if (question.field && question.options.length && !question.field.custom) return fieldset
  const custom = document.createElement('textarea')
  custom.rows = 1
  custom.placeholder = question.field?.placeholder || (question.options.length ? '或输入其他想法' : '输入你的回答')
  custom.dataset.custom = question.id
  custom.value = answer.custom || ''
  if (!question.multi_select) {
    custom.addEventListener('input', () => {
      if (custom.value.trim()) {
        fieldset.querySelectorAll('input').forEach(input => { input.checked = false })
      }
    })
    fieldset.addEventListener('change', event => {
      if (event.target instanceof HTMLInputElement) custom.value = ''
    })
  }
  fieldset.append(custom)
  return fieldset
}

function emptyAnswer(question) {
  return { id: question.id, selected: [], custom: null }
}

function currentAnswer() {
  const question = payload.questions[currentQuestionIndex]
  return savedAnswers.get(question.id) || emptyAnswer(question)
}

function readCurrentAnswer() {
  const fieldset = byId('question-form').querySelector('.question')
  return {
    id: fieldset.dataset.questionId,
    selected: [...fieldset.querySelectorAll('input:checked')].map(input => input.value),
    custom: fieldset.querySelector('textarea')?.value.trim() || null,
  }
}

function hasAnswer(answer) {
  return answer.selected.length > 0 || Boolean(answer.custom)
}

function saveCurrentAnswer(required) {
  const answer = readCurrentAnswer()
  const field = payload.questions[currentQuestionIndex].field
  if (required && (!field || field.required) && !hasAnswer(answer)) {
    byId('feedback').textContent = '请选择或填写回答'
    return false
  }
  if (hasAnswer(answer)) savedAnswers.set(answer.id, answer)
  else savedAnswers.delete(answer.id)
  byId('feedback').textContent = ''
  return true
}

function visibleIndexes() {
  const values = new Map()
  const indexes = []
  payload.questions.forEach((q, i) => {
    const f = q.field
    if (f?.when?.some(rule => {
      if (!values.has(rule.key)) return true
      const val = values.get(rule.key)
      const match = Array.isArray(val) ? val.includes(rule.value) : val === rule.value
      return rule.op === 'eq' ? !match : match
    })) return
    indexes.push(i)
    const answer = savedAnswers.get(q.id)
    if (!answer) return
    const choices = [...answer.selected, ...(answer.custom ? [answer.custom] : [])]
    const one = choices[0]
    const value = q.multi_select ? choices : f?.type === 'boolean' ? one === 'true'
      : ['integer', 'number'].includes(f?.type) ? Number(one) : one
    values.set(q.id, value)
  })
  return indexes
}

function actionButton(label, kind, onClick) {
  const button = document.createElement('button')
  button.className = `question-button ${kind}`
  button.type = 'button'
  button.textContent = label
  button.addEventListener('click', onClick)
  return button
}

function renderCurrentQuestion() {
  const form = byId('question-form')
  form.replaceChildren()
  const question = payload.questions[currentQuestionIndex]

  const progress = document.createElement('div')
  progress.className = 'question-progress'
  const progressText = document.createElement('span')
  const progressTrack = document.createElement('i')
  progress.append(progressText, progressTrack)

  const questionArea = document.createElement('div')
  questionArea.className = 'question-area'
  questionArea.append(renderQuestion(question, currentAnswer()))

  const actions = document.createElement('div')
  actions.className = 'question-actions'
  if (currentQuestionIndex > 0) {
    actions.append(actionButton('上一题', 'secondary', () => {
      saveCurrentAnswer(false)
      currentQuestionIndex = visibleIndexes().filter(i => i < currentQuestionIndex).at(-1) ?? 0
      renderCurrentQuestion()
    }))
  } else {
    actions.append(document.createElement('span'))
  }

  const advance = actionButton('下一题', 'primary', async () => {
    if (!saveCurrentAnswer(true)) return
    const next = visibleIndexes().find(i => i > currentQuestionIndex)
    if (next !== undefined) {
      currentQuestionIndex = next
      renderCurrentQuestion()
      return
    }
    await submitAnswers()
  })

  actions.append(advance)
  form.append(progress, questionArea, actions)
  const updateProgress = () => {
    const indexes = visibleIndexes()
    const step = indexes.indexOf(currentQuestionIndex) + 1
    progressText.textContent = `${step} / ${indexes.length}`
    progressTrack.style.setProperty('--progress', `${step / indexes.length * 100}%`)
    advance.textContent = step === indexes.length ? '提交' : '下一题'
  }
  if (question.field) {
    const onChange = () => {
      saveCurrentAnswer(false)
      updateProgress()
    }
    questionArea.addEventListener('input', onChange)
    questionArea.addEventListener('change', onChange)
  }
  updateProgress()
}

async function submitAnswers() {
  const requestId = payload.serial
  const buttons = [...document.querySelectorAll('.question-button')]
  buttons.forEach(button => { button.disabled = true })
  byId('feedback').textContent = '正在提交…'
  try {
    await invoke('answer_question', {
      request: {
        address: payload.address,
        client_id: payload.client_id,
        event_id: payload.event_id,
        answers: visibleIndexes().map(i => savedAnswers.get(payload.questions[i].id) || emptyAnswer(payload.questions[i])),
      },
    })
    await dismissBubble(requestId)
  } catch (error) {
    if (requestId !== payload?.serial) return
    byId('feedback').textContent = String(error)
    buttons.forEach(button => { button.disabled = false })
  }
}

function renderApproval() {
  const form = byId('question-form')
  form.replaceChildren()
  const approval = payload.approval

  const questionArea = document.createElement('div')
  questionArea.className = 'question-area'
  const box = document.createElement('div')
  box.className = 'question question-enter'

  const chip = document.createElement('div')
  chip.className = 'tool-chip'
  const badge = document.createElement('span')
  badge.className = 'tool-badge'
  badge.textContent = approval.tool_name
  chip.append(badge)
  if (approval.reason) {
    const reason = document.createElement('span')
    reason.className = 'tool-reason'
    reason.textContent = approval.reason
    chip.append(reason)
  }
  box.append(chip)
  questionArea.append(box)

  const actions = document.createElement('div')
  actions.className = 'question-actions'
  actions.append(actionButton('拒绝', 'secondary', () => submitApproval('rejected')))
  actions.append(actionButton('允许一次', 'primary', () => submitApproval('allowed-once')))

  form.append(questionArea, actions)
}

async function submitApproval(outcome) {
  const requestId = payload.serial
  const buttons = [...document.querySelectorAll('.question-button')]
  buttons.forEach(button => { button.disabled = true })
  byId('feedback').textContent = outcome === 'allowed-once' ? '正在允许…' : '正在拒绝…'
  try {
    await invoke('answer_approval', {
      request: {
        address: payload.address,
        client_id: payload.client_id,
        event_id: payload.event_id,
        outcome,
      },
    })
    await dismissBubble(requestId)
  } catch (error) {
    if (requestId !== payload?.serial) return
    byId('feedback').textContent = String(error)
    buttons.forEach(button => { button.disabled = false })
  }
}

async function render() {
  const ticket = ++revision
  const next = await invoke('get_bubble', { petId })
  if (ticket !== revision) return
  for (const key of drafts.keys()) if (!next?.pending.includes(key)) drafts.delete(key)
  if (!next) {
    clearTimeout(dismissTimer)
    payload = null
    savedAnswers.clear()
    byId('question-form').replaceChildren()
    return
  }
  const cycle = byId('next-bubble')
  cycle.hidden = next.pending.length < 2
  cycle.textContent = `待办 ${next.pending.length} · 下一条`
  if (payload?.serial === next.serial) {
    payload = next
    return
  }
  clearTimeout(dismissTimer)
  if (payload?.questions.length && next.pending.includes(payload.serial)) {
    saveCurrentAnswer(false)
    drafts.set(payload.serial, { index: currentQuestionIndex, answers: new Map(savedAnswers) })
  }
  payload = next
  const draft = drafts.get(payload.serial)
  currentQuestionIndex = draft?.index ?? 0
  savedAnswers.clear()
  draft?.answers.forEach((v, k) => savedAnswers.set(k, v))
  const isQuestion = payload.questions.length > 0 && Boolean(payload.event_id)
  const isApproval = Boolean(payload.approval) && Boolean(payload.event_id)
  const isInteractive = isQuestion || isApproval

  document.documentElement.dataset.event = payload.event_key
  byId('event-kind').textContent = payload.context || eventNames[payload.event_key] || '提示'
  byId('event-kind').title = payload.context || ''
  const cleanTitle = payload.session_id.startsWith('oc:')
    ? payload.title.replace(/^OpenCode · /, '') : payload.title
  byId('title').textContent = isApproval ? '需要审批' : cleanTitle
  byId('title').title = payload.title
  byId('title').hidden = isQuestion && cleanTitle === '待答问题'

  const bodyText = (payload.body || '').trim()
  const showBody = !isInteractive && Boolean(bodyText) && !fillerBodies.has(bodyText)
  byId('body').textContent = showBody ? bodyText : ''
  byId('body').hidden = !showBody

  byId('close-bubble').hidden = !isInteractive
  byId('feedback').textContent = ''

  const form = byId('question-form')
  form.replaceChildren()
  form.onsubmit = event => event.preventDefault()
  if (isQuestion) {
    renderCurrentQuestion()
  } else if (isApproval) {
    renderApproval()
  } else {
    dismissTimer = setTimeout(() => dismissBubble(next.serial), next.notices > 1 ? 2600 : 4600)
  }
}

byId('next-bubble').addEventListener('click', () => dismissBubble(payload?.serial, true))
byId('close-bubble').addEventListener('click', () => dismissBubble())
window.addEventListener('dsh-bubble-refresh', render)
render()
