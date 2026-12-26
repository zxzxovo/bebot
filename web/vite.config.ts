import path from 'node:path'
import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: {
      '@': path.resolve(import.meta.dirname, './src'),
    },
  },
  build: {
    rolldownOptions: {
      output: {
        codeSplitting: {
          groups: [
            { name: 'vendor-react', test: /[\\/]node_modules[\\/](react|react-dom|scheduler)[\\/]/, priority: 30 },
            { name: 'vendor-radix', test: /[\\/]node_modules[\\/](radix-ui|@radix-ui)[\\/]/, priority: 25 },
            { name: 'vendor-icons', test: /[\\/]node_modules[\\/]kubai-icons/, priority: 25 },
            { name: 'vendor-markdown', test: /[\\/]node_modules[\\/](react-markdown|remark-|rehype-|micromark|mdast|unist|hast|vfile|property-information|space-separated-tokens|comma-separated-tokens|decode-named-character-reference|character-entities)/, priority: 25 },
            { name: 'vendor-ui', test: /[\\/]node_modules[\\/](sonner|next-themes|class-variance-authority|cn|clsx|tailwind-merge)[\\/]/, priority: 20 },
          ],
        },
      },
    },
  },
  server: {
    proxy: {
      '/api': {
        target: 'http://127.0.0.1:3000',
        changeOrigin: true,
      },
    },
  },
})
