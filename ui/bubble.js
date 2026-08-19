const invoke = window.__TAURI__.core.invoke
const params = new URLSearchParams(location.search)
const petId = Number(params.get('pet'))
let dismissTimer
let payload

const eventNames = {
  task_started: '认真开工中',
  task_completed: '做好啦',
  question_pending: '想问问你',
  agent_error: '呜哇，出错了',
  background_job_completed: '后台有好消息',
  session_binding: '我会看着这里',
}

const byId = id => document.getElementById(id)

function choiceInput(question, option, index) {
  const label = document.createElement('label')
  label.className = 'choice'
  const input = document.createElement('input')
  input.type = question.multi_select ? 'checkbox' : 'radio'
  input.name = `question-${question.id}`
  input.value = option.label
  input.id = `q-${question.id}-${index}`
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

function renderQuestion(question) {
  const fieldset = document.createElement('fieldset')
  fieldset.className = 'question'
  fieldset.dataset.questionId = question.id
  fieldset.dataset.multi = String(question.multi_select)
  fieldset.style.border = '0'
  fieldset.style.margin = '0'
  fieldset.style.paddingInline = '0'
  const legend = document.createElement('legend')
  legend.textContent = question.header ? `${question.header} · ${question.question}` : question.question
  fieldset.append(legend)
  question.options.forEach((item, index) => fieldset.append(choiceInput(question, item, index)))
  const custom = document.createElement('textarea')
  custom.placeholder = question.options.length ? '或输入其他答案' : '输入你的回答'
  custom.dataset.custom = question.id
  if (!question.multi_select) {
    custom.addEventListener('input', () => {
      if (custom.value.trim()) fieldset.querySelectorAll('input').forEach(input => { input.checked = false })
    })
    fieldset.addEventListener('change', () => { custom.value = '' })
  }
  fieldset.append(custom)
  return fieldset
}

function collectAnswers() {
  return [...document.querySelectorAll('.question')].map(fieldset => ({
    id: fieldset.dataset.questionId,
    selected: [...fieldset.querySelectorAll('input:checked')].map(input => input.value),
    custom: fieldset.querySelector('textarea').value.trim() || null,
  }))
}

async function submit(event) {
  event.preventDefault()
  const button = document.querySelector('.submit')
  button.disabled = true
  byId('feedback').textContent = '正在提交…'
  try {
    await invoke('answer_question', {
      request: {
        address: payload.address,
        rpc_id: payload.rpc_id,
        session_id: payload.session_id,
        answers: collectAnswers(),
      },
    })
    byId('feedback').textContent = ''
    await invoke('dismiss_bubble', { petId })
  } catch (error) {
    byId('feedback').textContent = String(error)
    button.disabled = false
  }
}

async function render() {
  clearTimeout(dismissTimer)
  payload = await invoke('get_bubble', { petId })
  if (!payload) return
  document.documentElement.dataset.event = payload.event_key
  byId('event-kind').textContent = eventNames[payload.event_key] || '悄悄告诉你'
  byId('title').textContent = payload.title
  byId('body').textContent = payload.body
  byId('body').hidden = !payload.body
  byId('feedback').textContent = ''
  const form = byId('question-form')
  form.replaceChildren()
  if (payload.questions.length && payload.rpc_id) {
    payload.questions.forEach(question => form.append(renderQuestion(question)))
    const button = document.createElement('button')
    button.className = 'submit'
    button.type = 'submit'
    button.textContent = '提交回答'
    form.append(button)
    form.onsubmit = submit
  } else {
    form.onsubmit = null
    dismissTimer = setTimeout(() => invoke('dismiss_bubble', { petId }), 4600)
  }
}

window.addEventListener('dsh-bubble-refresh', render)
render()
