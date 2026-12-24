import {
  forwardRef,
  useEffect,
  useImperativeHandle,
  useRef,
  type ClipboardEvent,
  type KeyboardEvent,
} from 'react'
import { cn } from '@/lib/utils'

export interface ComposerMention {
  name: string
  handle?: string
}

export interface RichComposerHandle {
  /** Insert an inline `@name` mention chip at the last caret position (or at the end). */
  insertMention: (name: string, handle?: string) => void
  /**
   * Replace the editor content so the DOM matches the stored draft of the active
   * conversation. Does not report a change: the caller already holds this value.
   */
  setValue: (text: string, mentions?: ComposerMention[]) => void
  clear: () => void
  focus: () => void
}

interface RichComposerProps {
  placeholder: string
  disabled?: boolean
  className?: string
  ariaLabel?: string
  /**
   * Draft to show when the editor mounts. The parent remounts the composer per
   * conversation (via `key`), so this seeds each conversation's own draft.
   */
  initialText?: string
  initialMentions?: ComposerMention[]
  /** Reports the plain text and the mention chips currently in the editor. */
  onChange: (text: string, mentions: ComposerMention[]) => void
  onEnter: () => void
  onPasteImages: (files: File[]) => void
}

function serializeComposer(root: HTMLElement): string {
  let out = ''
  const walk = (node: Node) => {
    if (node.nodeType === Node.TEXT_NODE) {
      out += node.textContent ?? ''
      return
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return
    const el = node as HTMLElement
    if (el.dataset.mention !== undefined) {
      out += `@${el.dataset.mention}`
      return
    }
    if (el.tagName === 'BR') {
      out += '\n'
      return
    }
    const isBlock = el.tagName === 'DIV' || el.tagName === 'P'
    if (isBlock && out.length > 0 && !out.endsWith('\n')) out += '\n'
    el.childNodes.forEach(walk)
  }
  root.childNodes.forEach(walk)
  return out.replace(/\u00a0/g, ' ')
}

/** Mention chip labels in DOM order, so a draft can be rebuilt with its chips. */
function collectMentions(root: HTMLElement): ComposerMention[] {
  return Array.from(root.querySelectorAll<HTMLElement>('[data-mention]'))
    .map((el) => ({
      name: el.dataset.mention ?? '',
      handle: el.dataset.mentionHandle,
    }))
    .filter((mention) => mention.name.length > 0)
}

function createMentionChip(name: string, handle?: string): HTMLElement {
  const chip = document.createElement('span')
  chip.className = 'rich-mention'
  chip.contentEditable = 'false'
  chip.dataset.mention = name
  if (handle) {
    chip.dataset.mentionHandle = handle
    chip.title = `@${name}（${handle}）`
  }
  chip.textContent = `@${name}`
  return chip
}

/**
 * Rebuilds the editor content from a stored draft: `@name` tokens listed in
 * `mentions` become chips again, everything else stays plain text. Does not notify
 * the owner, because the caller already holds this exact value.
 */
function applyEditorValue(
  el: HTMLElement,
  text: string,
  mentions: readonly ComposerMention[]
) {
  el.textContent = ''
  const fragment = document.createDocumentFragment()
  const pending = mentions.filter((mention) => mention.name.length > 0)
  let rest = text
  for (;;) {
    let bestIndex = -1
    let bestMention: ComposerMention | null = null
    for (const mention of pending) {
      const index = rest.indexOf(`@${mention.name}`)
      if (index === -1) continue
      if (bestIndex === -1 || index < bestIndex) {
        bestIndex = index
        bestMention = mention
      }
    }
    if (bestIndex === -1 || !bestMention) break
    if (bestIndex > 0) {
      fragment.appendChild(document.createTextNode(rest.slice(0, bestIndex)))
    }
    fragment.appendChild(createMentionChip(bestMention.name, bestMention.handle))
    rest = rest.slice(bestIndex + bestMention.name.length + 1)
  }
  if (rest.length > 0) fragment.appendChild(document.createTextNode(rest))
  el.appendChild(fragment)
  el.dataset.empty =
    text.trim().length === 0 && !el.querySelector('[data-mention]') ? 'true' : 'false'
}

export const RichComposer = forwardRef<RichComposerHandle, RichComposerProps>(
  function RichComposer(
    {
      placeholder,
      disabled,
      className,
      ariaLabel,
      initialText = '',
      initialMentions = [],
      onChange,
      onEnter,
      onPasteImages,
    },
    ref
  ) {
    const editorRef = useRef<HTMLDivElement>(null)
    const savedRangeRef = useRef<Range | null>(null)
    // The seed belongs to the mount; the parent remounts the composer per conversation.
    const seedRef = useRef({ text: initialText, mentions: initialMentions })

    const captureSelection = () => {
      const el = editorRef.current
      const sel = window.getSelection()
      if (!el || !sel || sel.rangeCount === 0) return
      const range = sel.getRangeAt(0)
      if (el.contains(range.commonAncestorContainer)) {
        savedRangeRef.current = range.cloneRange()
      }
    }

    const emitChange = () => {
      const el = editorRef.current
      if (!el) return
      const text = serializeComposer(el)
      el.dataset.empty =
        text.trim().length === 0 && !el.querySelector('[data-mention]') ? 'true' : 'false'
      captureSelection()
      onChange(text, collectMentions(el))
    }

    // Remember the caret inside the editor so menu-triggered inserts land where the user was typing.
    useEffect(() => {
      document.addEventListener('selectionchange', captureSelection)
      return () => document.removeEventListener('selectionchange', captureSelection)
    }, [])

    // Seed the editor with the draft of the conversation this instance was mounted for.
    useEffect(() => {
      const el = editorRef.current
      const seed = seedRef.current
      if (!el) return
      if (seed.text === '' && seed.mentions.length === 0) return
      applyEditorValue(el, seed.text, seed.mentions)
    }, [])

    const placeCaretAtEnd = () => {
      const el = editorRef.current
      if (!el) return
      const range = document.createRange()
      range.selectNodeContents(el)
      range.collapse(false)
      const sel = window.getSelection()
      sel?.removeAllRanges()
      sel?.addRange(range)
    }

    const insertMention = (name: string, handle?: string) => {
      const el = editorRef.current
      if (!el || disabled) return
      el.focus()
      // Prefer the live caret when it is still inside the editor; fall back to the last
      // remembered caret (e.g. after the user clicked the context menu with the mouse).
      let range: Range | null = null
      const sel = window.getSelection()
      if (sel && sel.rangeCount > 0) {
        const live = sel.getRangeAt(0)
        if (el.contains(live.commonAncestorContainer)) {
          range = live
        }
      }
      if (!range && savedRangeRef.current && el.contains(savedRangeRef.current.commonAncestorContainer)) {
        range = savedRangeRef.current
      }
      if (!range) {
        placeCaretAtEnd()
        const selAtEnd = window.getSelection()
        range = selAtEnd && selAtEnd.rangeCount > 0 ? selAtEnd.getRangeAt(0) : null
      }
      if (!range) return
      range.deleteContents()

      const chip = createMentionChip(name, handle)
      const spacer = document.createTextNode(' ')
      const fragment = document.createDocumentFragment()
      fragment.appendChild(chip)
      fragment.appendChild(spacer)
      range.insertNode(fragment)

      const after = document.createRange()
      after.setStartAfter(spacer)
      after.collapse(true)
      const selNow = window.getSelection()
      selNow?.removeAllRanges()
      selNow?.addRange(after)
      savedRangeRef.current = after.cloneRange()
      emitChange()
    }

    const setValue = (text: string, mentions: ComposerMention[] = []) => {
      const el = editorRef.current
      if (!el) return
      applyEditorValue(el, text, mentions)
      savedRangeRef.current = null
    }

    useImperativeHandle(ref, () => ({
      insertMention,
      setValue,
      clear: () => {
        const el = editorRef.current
        if (!el) return
        el.innerHTML = ''
        el.dataset.empty = 'true'
        savedRangeRef.current = null
        onChange('', [])
      },
      focus: () => editorRef.current?.focus(),
    }))

    const insertPlainText = (text: string) => {
      const el = editorRef.current
      const sel = window.getSelection()
      if (!el || !sel || sel.rangeCount === 0) return
      const range = sel.getRangeAt(0)
      if (!el.contains(range.commonAncestorContainer)) return
      range.deleteContents()
      const node = document.createTextNode(text)
      range.insertNode(node)
      const after = document.createRange()
      after.setStartAfter(node)
      after.collapse(true)
      sel.removeAllRanges()
      sel.addRange(after)
      savedRangeRef.current = after.cloneRange()
      emitChange()
    }

    const handleKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
      if (e.nativeEvent.isComposing) return
      if (e.key === 'Enter') {
        if (e.shiftKey) {
          e.preventDefault()
          insertPlainText('\n')
        } else {
          e.preventDefault()
          onEnter()
        }
      }
    }

    const handlePaste = (e: ClipboardEvent<HTMLDivElement>) => {
      const images = Array.from(e.clipboardData.files).filter((file) =>
        file.type.startsWith('image/')
      )
      if (images.length > 0) {
        e.preventDefault()
        onPasteImages(images)
        return
      }
      const text = e.clipboardData.getData('text/plain')
      if (text) {
        e.preventDefault()
        insertPlainText(text)
      }
    }

    return (
      <div
        ref={editorRef}
        role="textbox"
        aria-multiline="true"
        aria-label={ariaLabel}
        aria-disabled={disabled}
        contentEditable={!disabled}
        suppressContentEditableWarning
        data-placeholder={placeholder}
        data-empty="true"
        onInput={emitChange}
        onKeyDown={handleKeyDown}
        onKeyUp={captureSelection}
        onMouseUp={captureSelection}
        onBlur={captureSelection}
        onPaste={handlePaste}
        className={cn(
          'rich-composer min-h-[38px] max-h-36 flex-1 overflow-y-auto whitespace-pre-wrap break-words px-2 py-2 text-sm leading-6 outline-none',
          disabled && 'pointer-events-none opacity-60',
          className
        )}
      />
    )
  }
)
