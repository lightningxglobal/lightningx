// 浏览器里生成 Ed25519 密钥对（WebCrypto）。私钥只在调用方的内存里，不写存储、不发往服务端；
// 浏览器不支持 Ed25519 时 ed25519Supported() 为 false，页面只留「粘贴公钥」。

function base64(bytes: Uint8Array): string {
  let s = ''
  for (const b of bytes) s += String.fromCharCode(b)
  return btoa(s)
}

/** PKCS#8 私钥的 PEM 文本（64 列折行）。 */
function pem(pkcs8: Uint8Array): string {
  const body = base64(pkcs8).match(/.{1,64}/g)?.join('\n') ?? ''
  const label = 'PRIVATE KEY'
  return `-----BEGIN ${label}-----\n${body}\n-----END ${label}-----`
}

export async function ed25519Supported(): Promise<boolean> {
  try {
    if (typeof crypto === 'undefined' || crypto.subtle === undefined) return false
    await crypto.subtle.generateKey({ name: 'Ed25519' }, true, ['sign', 'verify'])
    return true
  } catch {
    return false
  }
}

export interface GeneratedKeyPair {
  /** 32 字节公钥的标准 Base64（44 个字符），直接交给创建接口。 */
  publicKey: string
  /** PKCS#8 私钥的 PEM。 */
  privateKeyPem: string
}

export async function generateEd25519(): Promise<GeneratedKeyPair> {
  const pair = (await crypto.subtle.generateKey({ name: 'Ed25519' }, true, ['sign', 'verify'])) as CryptoKeyPair
  const raw = new Uint8Array(await crypto.subtle.exportKey('raw', pair.publicKey))
  const pkcs8 = new Uint8Array(await crypto.subtle.exportKey('pkcs8', pair.privateKey))
  return { publicKey: base64(raw), privateKeyPem: pem(pkcs8) }
}

export const PUBLIC_KEY_RE = /^[A-Za-z0-9+/]{43}=$/
