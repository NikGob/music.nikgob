import test from 'node:test'
import assert from 'node:assert/strict'
import {
  profilesKey, sessionTokensKey, sanitizeProfiles, readSessionTokens,
  saveSessionToken, removeSessionToken
} from '../js/storage.js'

function storage(initial = {}) {
  const values = new Map(Object.entries(initial))
  return {
    getItem: key => values.get(key) ?? null,
    setItem: (key,value) => values.set(key,String(value)),
    removeItem: key => values.delete(key),
    value: key => values.get(key)
  }
}

test('profile sanitization strips tokens and deduplicates bases',()=>{
  assert.deepEqual(sanitizeProfiles([
    {base:'https://music.example',token:'owner-secret'},
    {base:'https://music.example',token:'guest-secret'},
    {base:'http://other.example',token:'secret'},
    {token:'missing-base'}, null
  ]),[{base:'https://music.example'},{base:'http://other.example'}])
  const local = storage({[profilesKey]:JSON.stringify([{base:'https://music.example',token:'legacy'}])})
  const sanitized = sanitizeProfiles(JSON.parse(local.getItem(profilesKey)))
  local.setItem(profilesKey,JSON.stringify(sanitized))
  assert.deepEqual(JSON.parse(local.getItem(profilesKey)),[{base:'https://music.example'}])
})

test('guest token persistence is session-only',()=>{
  const session = storage()
  saveSessionToken(session,'https://music.example','guest-secret')
  assert.deepEqual(readSessionTokens(session),{'https://music.example':'guest-secret'})
  assert.equal(session.value(profilesKey),undefined)
  assert.equal(JSON.parse(session.value(sessionTokensKey))['https://music.example'],'guest-secret')
  removeSessionToken(session,'https://music.example')
  assert.deepEqual(readSessionTokens(session),{})
})
