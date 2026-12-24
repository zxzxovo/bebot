import { memo, useState } from 'react'
import Markdown, { defaultUrlTransform } from 'react-markdown'
import remarkGfm from 'remark-gfm'
import type { AttachmentDto } from '@/types/domain'

const LOCAL_IMAGE = /^\/api\/media\/[\w-][\w.-]*\.(?:png|jpe?g|webp|gif)$/

export function MessageImage({ src, label, attachment = false }: {
  src?: string
  label: string
  attachment?: boolean
}) {
  const [failedHref, setFailedHref] = useState<string>()
  const href = defaultUrlTransform(src ?? '')
  if (!href) return <>{label}</>
  if (failedHref === href) {
    return <span className="text-muted-foreground">{label}（图片不可用）</span>
  }
  if (!LOCAL_IMAGE.test(href)) {
    return (
      <a href={href} target="_blank" rel="noopener noreferrer" className="underline underline-offset-2">
        {label}（打开图片）
      </a>
    )
  }
  return (
    <a href={href} target="_blank" rel="noopener noreferrer" className="block w-fit overflow-hidden rounded-lg border border-border-subtle bg-background">
      <img
        src={href}
        alt={label}
        onError={() => setFailedHref(href)}
        loading={attachment ? 'lazy' : undefined}
        className={attachment ? 'max-h-64 max-w-full object-contain' : 'max-h-80 max-w-full object-contain'}
      />
    </a>
  )
}

const REMARK_PLUGINS = [remarkGfm]
const COMPONENTS: React.ComponentProps<typeof Markdown>['components'] = {
  a: ({ href, children }) => href ? (
    <a href={href} target="_blank" rel="noopener noreferrer" className="underline underline-offset-2">
      {children}
    </a>
  ) : <>{children}</>,
  img: ({ src, alt }) => <MessageImage src={src} label={alt || '图片'} />,
  table: ({ children }) => <div className="overflow-x-auto"><table>{children}</table></div>,
}

export const MessageBody = memo(function MessageBody({ content, attachments }: {
  content: string
  attachments?: AttachmentDto[]
}) {
  const components: typeof COMPONENTS = attachments?.length ? {
    ...COMPONENTS,
    // Some models still echo the tool URL. Keep the attachment and suppress its inline twin.
    img: ({ src, alt }) => attachments.some((image) => image.url === src?.split(/[?#]/, 1)[0])
      ? null
      : <MessageImage src={src} label={alt || '图片'} />,
  } : COMPONENTS
  return (
    <div className="min-w-0 wrap-anywhere whitespace-normal [&>*+*]:mt-2 [&_p]:whitespace-pre-wrap [&_ol]:list-decimal [&_ul]:list-disc [&_li]:ms-5 [&_blockquote]:border-s-2 [&_blockquote]:ps-3 [&_pre]:overflow-x-auto [&_pre]:rounded-md [&_pre]:bg-foreground/10 [&_pre]:p-2.5 [&_pre]:whitespace-pre [&_code]:font-mono [&_td]:border [&_td]:px-2 [&_th]:border [&_th]:px-2">
      <Markdown skipHtml remarkPlugins={REMARK_PLUGINS} components={components}>
        {content}
      </Markdown>
    </div>
  )
})
