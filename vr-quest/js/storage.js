export const profilesKey = 'nikgob.spatial.profiles'
export const sessionTokensKey = 'nikgob.spatial.sessionTokens'

export function sanitizeProfiles(value) {
  if (!Array.isArray(value)) return []
  const seen = new Set()
  return value.reduce((result, profile) => {
    const base = profile && typeof profile.base === 'string' ? profile.base : ''
    if (base && !seen.has(base)) {
      seen.add(base)
      result.push({base})
    }
    return result
  }, [])
}

export function readSessionTokens(storage) {
  try {
    const value = JSON.parse(storage.getItem(sessionTokensKey) || '{}')
    if (!value || typeof value !== 'object' || Array.isArray(value)) return {}
    return Object.fromEntries(Object.entries(value)
      .filter(([base, token]) => base && typeof token === 'string' && token))
  } catch { return {} }
}

export function saveSessionToken(storage, base, token) {
  const tokens = readSessionTokens(storage)
  tokens[base] = token
  storage.setItem(sessionTokensKey, JSON.stringify(tokens))
}

export function removeSessionToken(storage, base) {
  const tokens = readSessionTokens(storage)
  delete tokens[base]
  storage.setItem(sessionTokensKey, JSON.stringify(tokens))
}
