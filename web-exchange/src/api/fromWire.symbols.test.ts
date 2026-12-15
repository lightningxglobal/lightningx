import { describe, expect, it } from 'vitest'
import { errorEnvelope, eventFromWire, orderViewFromWire, symbolFromWire } from './fromWire'

describe('DEC1 symbols fixed decimals', () => {
  it.each([
    ['BTC_USDT', 5, 8, '0.01000', '0.01000000', '0.03000000', 1000n, 1000000n, 3000000n],
    ['ETH_USDT', 4, 6, '0.0010', '0.001000', '0.010000', 10n, 1000n, 10000n],
    ['LARGE', 2, 4, '90071992547409.93', '900719925474.0995', '922337203685477.5807', 9007199254740993n, 9007199254740995n, 9223372036854775807n],
    ['PRICE_ZERO_SCALE', 0, 18, '9223372036854775807', '0.009007199254740993', '9.223372036854775807', 9223372036854775807n, 9007199254740993n, 9223372036854775807n],
    ['QTY_ZERO_SCALE', 18, 0, '9.223372036854775807', '9007199254740993', '9223372036854775807', 9223372036854775807n, 9007199254740993n, 9223372036854775807n],
    ['SMALLEST_UNIT', 18, 18, '0.000000000000000001', '0.000000000000000002', '0.000000000000000003', 1n, 2n, 3n],
    ['INTEGER_UNITS', 0, 0, '1', '2', '3', 1n, 2n, 3n],
  ] as const)('restores %s to exact scaled bigint values', (symbol, priceScale, qtyScale, tickSize, stepSize, minQty, wantTick, wantStep, wantMin) => {
    expect(symbolFromWire({
      symbol, trading_state: 'TRADING', price_scale: priceScale, qty_scale: qtyScale,
      tick_size: tickSize, step_size: stepSize, min_qty: minQty,
    })).toEqual({
      symbol, tradingState: 'TRADING', priceScale, qtyScale,
      tickSize: wantTick, stepSize: wantStep, minQty: wantMin,
    })
  })

  const integerSymbol = {
    symbol: 'X', trading_state: 'TRADING', price_scale: 0, qty_scale: 0,
    tick_size: '1', step_size: '2', min_qty: '3',
  }

  describe.each(['tick_size', 'step_size', 'min_qty'] as const)('%s validation', (key) => {
    it.each([
      ['JSON number', 1],
      ['null', null],
      ['boolean', true],
      ['array', []],
      ['object', {}],
      ['empty string', ''],
      ['whitespace', ' '],
      ['leading whitespace', ' 1'],
      ['trailing whitespace', '1 '],
      ['trailing newline', '1\n'],
      ['lowercase exponent', '1e0'],
      ['uppercase exponent', '1E0'],
      ['leading plus', '+1'],
      ['negative', '-1'],
      ['negative zero', '-0'],
      ['zero', '0'],
      ['decimal at scale zero', '1.0'],
      ['missing integer part', '.1'],
      ['missing fractional part', '1.'],
      ['above int64', '9223372036854775808'],
    ] as const)('rejects %s at scale zero', (_label, value) => {
      expect(() => symbolFromWire({ ...integerSymbol, [key]: value })).toThrow()
    })

    it.each([
      ['raw integer', '1'],
      ['too few decimal places', '1.2'],
      ['too many decimal places', '1.234'],
      ['missing integer part', '.01'],
      ['missing fractional part', '1.'],
      ['zero', '0.00'],
      ['negative', '-0.01'],
      ['leading plus', '+0.01'],
      ['exponent', '1e-2'],
      ['leading whitespace', ' 0.01'],
      ['trailing whitespace', '0.01 '],
      ['trailing newline', '0.01\n'],
      ['above int64 after scaling', '92233720368547758.08'],
    ] as const)('rejects %s at scale two', (_label, value) => {
      expect(() => symbolFromWire({
        ...integerSymbol, price_scale: 2, qty_scale: 2,
        tick_size: '0.01', step_size: '0.02', min_qty: '0.03', [key]: value,
      })).toThrow()
    })

    it('rejects a missing field', () => {
      const raw: Record<string, unknown> = { ...integerSymbol }
      delete raw[key]
      expect(() => symbolFromWire(raw)).toThrow()
    })
  })

  describe.each(['price_scale', 'qty_scale'] as const)('%s metadata', (key) => {
    it.each([-1, 19, 1.5, '2', null])('rejects invalid scale %s', (value) => {
      expect(() => symbolFromWire({ ...integerSymbol, [key]: value })).toThrow()
    })

    it('rejects a missing scale', () => {
      const raw: Record<string, unknown> = { ...integerSymbol }
      delete raw[key]
      expect(() => symbolFromWire(raw)).toThrow()
    })
  })
})

describe('non-symbol int64 compatibility', () => {
  const event = {
    seq_no: '9007199254740993', ts_ns: '9223372036854775807', symbol: 'X',
    book_delta: { bids: [{ price: '9223372036854775807', qty: '-9223372036854775808' }], asks: [{ price: '0', qty: '0' }] },
  }

  it('preserves integer event identities and market values without decimal scaling', () => {
    expect(eventFromWire(event)).toEqual({
      seqNo: 9007199254740993n, tsNs: 9223372036854775807n, symbol: 'X',
      body: { case: 'bookDelta', value: {
        bids: [{ price: 9223372036854775807n, qty: -9223372036854775808n }], asks: [{ price: 0n, qty: 0n }],
      } },
    })
  })

  it.each([1, '1.00'])('continues rejecting non-integer identity fields %s', (value) => {
    expect(() => eventFromWire({ ...event, seq_no: value })).toThrow()
  })

  it('rejects a JSON number price: it may already have lost precision', () => {
    expect(() => eventFromWire({ ...event, book_delta: { ...event.book_delta, bids: [{ price: 1, qty: '1.00' }] } })).toThrow()
  })

  it('preserves order view integer identities and signed quantities', () => {
    expect(orderViewFromWire({
      exch_order_id: '9007199254740993', client_order_id: 'client', symbol: 'X',
      side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC',
      price: '92233720368547.75807', qty: '-92233720368.54775808', filled_qty: '0.00000000', remaining_qty: '0.00000001',
      status: 'ORDER_STATUS_NEW', err_code: 0, err_msg: '', ts_ns: '9223372036854775807',
    })).toEqual({
      exchOrderId: 9007199254740993n, clientOrderId: 'client', symbol: 'X',
      side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC',
      price: 9223372036854775807n, qty: -9223372036854775808n, filledQty: 0n, remainingQty: 1n,
      status: 'ORDER_STATUS_NEW', errCode: 0, errMsg: '', tsNs: 9223372036854775807n,
    })
  })

  it('preserves signed error envelope integers', () => {
    expect(errorEnvelope({
      err_code: 9003, err_msg: 'Send failed', retry: 'RETRY_BACKOFF',
      retry_after_ms: '-9223372036854775808', request_id: 'request',
    }, 'error')).toEqual({
      errCode: 9003, errMsg: 'Send failed', retry: 'RETRY_BACKOFF',
      retryAfterMs: -9223372036854775808n, requestId: 'request',
    })
  })
})
