import { phrase } from './demo.js'

self.onmessage = ({ data:roots }) => {
  for (const root of roots) {
    const samples = phrase(root)
    self.postMessage({ root, samples },[samples.buffer])
  }
  self.close()
}
