import { forwardRef, useEffect, useImperativeHandle, useRef, type ClipboardEvent, type KeyboardEvent } from 'react'
import { cn } from '@/lib/utils'

export interface ComposerMention { name: string; handle?: string }
export interface RichComposerHandle {
  insertMention: (name: string, handle?: string) => void
  setValue: (text: string, mentions?: ComposerMention[]) => void
  clear: () => void
  focus: () => void
}
interface RichComposerProps {
  placeholder: string; disabled?: boolean; className?: string; ariaLabel?: string
  initialText?: string; initialMentions?: ComposerMention[]
  onChange: (text: string, mentions: ComposerMention[]) => void
  onEnter: () => void; onPasteImages: (files: File[]) => void
}

function serializeComposer(root: HTMLElement): string {
  let out = ''
  const walk = (node: Node) => {
    if (node.nodeType === Node.TEXT_NODE) { out += node.textContent ?? ''; return }
    if (node.nodeType !== Node.ELEMENT_NODE) return
    const el = node as HTMLElement
    if (el.dataset.mention !== undefined) { out += `@${el.dataset.mention}`; return }
    if (el.tagName === 'BR') { out += '\n'; return }
    if ((el.tagName === 'DIV' || el.tagName === 'P') && out.length > 0 && !out.endsWith('\n')) out += '\n'
    el.childNodes.forEach(walk)
  }
  root.childNodes.forEach(walk)
  return out.replace(/\u00a0/g, ' ')
}

function collectMentions(root: HTMLElement): ComposerMention[] {
  return Array.from(root.querySelectorAll<HTMLElement>('[data-mention]'))
    .map((el) => ({ name: el.dataset.mention ?? '', handle: el.dataset.mentionHandle }))
    .filter((m) => m.name.length > 0)
}

function createMentionChip(name: string, handle?: string): HTMLElement {
  const chip = document.createElement('span')
  chip.className = 'rich-mention'
  chip.contentEditable = 'false'
  chip.dataset.mention = name
  if (handle) { chip.dataset.mentionHandle = handle; chip.title = `@${name}（${handle}）` }
  chip.textContent = `@${name}`
  return chip
}

function applyEditorValue(el: HTMLElement, text: string, mentions: readonly ComposerMention[]) {
  el.textContent = ''
  const fragment = document.createDocumentFragment()
  const pending = mentions.filter((m) => m.name.length > 0)
  let rest = text
  for (;;) {
    let bestIdx = -1
    let best: ComposerMention | null = null
    for (const m of pending) {
      const idx = rest.indexOf(`@${m.name}`)
      if (idx !== -1 && (bestIdx === -1 || idx < bestIdx)) { bestIdx = idx; best = m }
    }
    if (bestIdx === -1 || !best) break
    if (bestIdx > 0) fragment.appendChild(document.createTextNode(rest.slice(0, bestIdx)))
    fragment.appendChild(createMentionChip(best.name, best.handle))
    rest = rest.slice(bestIdx + best.name.length + 1)
  }
  if (rest.length > 0) fragment.appendChild(document.createTextNode(rest))
  el.appendChild(fragment)
  el.dataset.empty = text.trim().length === 0 && !el.querySelector('[data-mention]') ? 'true' : 'false'
}

function moveCaretAfter(node: Node, savedRangeRef: { current: Range | null }) {
  const after = document.createRange()
  after.setStartAfter(node)
  after.collapse(true)
  const sel = window.getSelection()
  sel?.removeAllRanges()
  sel?.addRange(after)
  savedRangeRef.current = after.cloneRange()
}

export const RichComposer = forwardRef<RichComposerHandle, RichComposerProps>(function RichComposer(
  { placeholder, disabled, className, ariaLabel, initialText = '', initialMentions = [], onChange, onEnter, onPasteImages },
  ref
) {
  const editorRef = useRef<HTMLDivElement>(null)
  const savedRangeRef = useRef<Range | null>(null)
  const seedRef = useRef({ text: initialText, mentions: initialMentions })

  const captureSelection = () => {
    const el = editorRef.current
    const sel = window.getSelection()
    if (!el || !sel || sel.rangeCount === 0) return
    const range = sel.getRangeAt(0)
    if (el.contains(range.commonAncestorContainer)) savedRangeRef.current = range.cloneRange()
  }

  const emitChange = () => {
    const el = editorRef.current
    if (!el) return
    const text = serializeComposer(el)
    el.dataset.empty = text.trim().length === 0 && !el.querySelector('[data-mention]') ? 'true' : 'false'
    captureSelection()
    onChange(text, collectMentions(el))
  }

  useEffect(() => {
    document.addEventListener('selectionchange', captureSelection)
    return () => document.removeEventListener('selectionchange', captureSelection)
  }, [])

  useEffect(() => {
    const el = editorRef.current
    const { text, mentions } = seedRef.current
    if (el && (text !== '' || mentions.length > 0)) applyEditorValue(el, text, mentions)
  }, [])

  const resolveRange = (el: HTMLElement, fallbackToEnd: boolean): Range | null => {
    const sel = window.getSelection()
    if (sel && sel.rangeCount > 0 && el.contains(sel.getRangeAt(0).commonAncestorContainer)) return sel.getRangeAt(0)
    if (savedRangeRef.current && el.contains(savedRangeRef.current.commonAncestorContainer)) return savedRangeRef.current
    if (!fallbackToEnd) return null
    const range = document.createRange()
    range.selectNodeContents(el)
    range.collapse(false)
    sel?.removeAllRanges()
    sel?.addRange(range)
    return sel && sel.rangeCount > 0 ? sel.getRangeAt(0) : null
  }

  const insertMention = (name: string, handle?: string) => {
    const el = editorRef.current
    if (!el || disabled) return
    el.focus()
    const range = resolveRange(el, true)
    if (!range) return
    range.deleteContents()
    const spacer = document.createTextNode(' ')
    const fragment = document.createDocumentFragment()
    fragment.append(createMentionChip(name, handle), spacer)
    range.insertNode(fragment)
    moveCaretAfter(spacer, savedRangeRef)
    emitChange()
  }

  useImperativeHandle(ref, () => ({
    insertMention,
    setValue: (text, mentions = []) => {
      if (!editorRef.current) return
      applyEditorValue(editorRef.current, text, mentions)
      savedRangeRef.current = null
    },
    clear: () => {
      if (!editorRef.current) return
      editorRef.current.innerHTML = ''
      editorRef.current.dataset.empty = 'true'
      savedRangeRef.current = null
      onChange('', [])
    },
    focus: () => editorRef.current?.focus(),
  }))

  const insertPlainText = (text: string) => {
    const el = editorRef.current
    const range = el ? resolveRange(el, false) : null
    if (!range) return
    range.deleteContents()
    const node = document.createTextNode(text)
    range.insertNode(node)
    moveCaretAfter(node, savedRangeRef)
    emitChange()
  }

  const handleKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.nativeEvent.isComposing || e.key !== 'Enter') return
    e.preventDefault()
    if (e.shiftKey) insertPlainText('\n')
    else onEnter()
  }

  const handlePaste = (e: ClipboardEvent<HTMLDivElement>) => {
    const images = Array.from(e.clipboardData.files).filter((f) => f.type.startsWith('image/'))
    if (images.length > 0) { e.preventDefault(); onPasteImages(images); return }
    const text = e.clipboardData.getData('text/plain')
    if (text) { e.preventDefault(); insertPlainText(text) }
  }

  return (
    <div
      ref={editorRef} role="textbox" aria-multiline="true" aria-label={ariaLabel} aria-disabled={disabled}
      contentEditable={!disabled} suppressContentEditableWarning data-placeholder={placeholder} data-empty="true"
      onInput={emitChange} onKeyDown={handleKeyDown} onKeyUp={captureSelection} onMouseUp={captureSelection}
      onBlur={captureSelection} onPaste={handlePaste}
      className={cn('rich-composer min-h-8 max-h-36 flex-1 overflow-y-auto whitespace-pre-wrap break-words px-2 py-1 text-sm leading-6 outline-none', disabled && 'pointer-events-none opacity-60', className)}
    />
  )
})
