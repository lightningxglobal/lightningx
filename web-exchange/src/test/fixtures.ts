import { readFileSync } from 'node:fs'
import { eventFromWire, eventsFromWire, symbolsFromWire } from '../api/fromWire'

const read = (name: string): unknown => JSON.parse(readFileSync(`testdata/fixtures/${name}`, 'utf8'))

export const rawStream = read('event_stream.json')
export const events = eventsFromWire(rawStream)
export const bookDeltaEvent = eventFromWire(read('book_delta.json'), 'book_delta.json')
export const symbols = symbolsFromWire(read('symbols.json'))

export function sym(name: string) {
  const s = symbols.find((x) => x.symbol === name)
  if (!s) throw new Error(name)
  return s
}

export const rawTOB = read('top_of_book.json')
