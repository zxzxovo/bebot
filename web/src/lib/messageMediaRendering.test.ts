import { expect, test } from 'bun:test'
import { createElement, Fragment } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { MessageAttachments } from '@/components/chat/MessageAttachments'
import { MessageBody } from '@/components/chat/MessageBody'

const url = '/api/media/img-0123456789abcdef0123456789abcdef-abcdef0123456789abcdef0123456789.png'
const attachments = [{ url, filename: '画.png', mimeType: 'image/png', sizeBytes: 3 }]

test('a generated attachment and its echoed Markdown render as one image', () => {
  const content = `画好啦 ![重复图片][same] ![老图片](/api/media/legacy.png)\n\n[same]: ${url} "画"`
  const html = renderToStaticMarkup(createElement(
    Fragment,
    null,
    createElement(MessageAttachments, { attachments }),
    createElement(MessageBody, { content, attachments }),
  ))
  expect(html.match(/<img\b[^>]*>/g)).toHaveLength(2)
  expect(html).toContain('alt="画.png"')
  expect(html).toContain('alt="老图片"')
  expect(html).not.toContain('alt="重复图片"')
  expect(html).toContain('画好啦')
})
