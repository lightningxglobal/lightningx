import { read } from './http'

export interface Order {
  order_id: string
  client_order_id: string | null
  symbol: string
  side: string
  price: string | null
  quantity: string
  filled_quantity: string
  status: string
}
export interface Position {
  symbol: string
  side: string
  quantity: string
  entry_price: string
  used_margin: string
}
export interface Funds {
  available: string
  equity: string
  used_margin: string
  order_margin: string
}
interface Page<T> {
  items: T[]
  total_pages: number
}

export async function transferStatus(token: string, id: string) {
  for (let page = 1; ; page++) {
    const result = await read<Page<{ client_transfer_id: string; status: string }>>('transfers?page=' + page, token)
    const row = result.items.find((t) => t.client_transfer_id === id)
    if (row) return row.status
    if (page >= result.total_pages) return 'pending'
  }
}
