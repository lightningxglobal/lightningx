#[cfg(test)]
mod sbe_encoding_tests {
    use crate::OrderUpdateMsg;
    use crate::wire::sbe::{
        self, CancelOrderRequest, NewOrderRequest, TEMPLATE_ORDER_UPDATE,
        TEMPLATE_TRADE_NOTIFICATION, TradeNotification,
    };

    #[test]
    fn rejection_keeps_its_source_in_the_existing_wire_frame() {
        let reject = OrderUpdateMsg::rejected(7, 9, lightning_model::OrderReason::InvalidSide, 2);
        let mut old = [0; 80];
        assert_eq!(sbe::encode_order_update(&reject, &mut old), Ok(80));
        assert_eq!(sbe::decode_order_update(&old).unwrap().source(), 0);
        for (symbol, code) in [("BTC_USDT", 1), ("ETH_USDT", 2), ("SOL_USDT", 3)] {
            assert_eq!(crate::order_update_source(symbol), Some(code));
            assert_eq!(crate::order_update_source_symbol(code), Some(symbol));
            let mut tagged = [0; 80];
            sbe::encode_order_update(&reject.with_source(code), &mut tagged).unwrap();
            assert_eq!(sbe::decode_order_update(&tagged).unwrap().source(), code);
            tagged[11] = 0;
            assert_eq!(tagged, old);
        }
    }

    // Test OrderUpdateMsg SBE encoding (with header)
    #[test]
    fn test_orderupdate_sbe_encoding_with_header() {
        let msg = OrderUpdateMsg {
            kind: 1, // ACCEPTED
            reject_reason: 0,
            exact_reason: 0,
            _pad1: [0; 5],
            sequence: 77,
            order_id: 12345,
            client_order_id: 67890,
            participant_id: 1,
            fill_price: 50000.0,
            fill_qty: 15.0,
            remaining_qty: 5.0,
            timestamp: 1234567890,
        };

        let mut data = [0u8; 80];
        sbe::encode_order_update(&msg, &mut data).unwrap();

        // Verify header
        assert_eq!(u16::from_le_bytes([data[0], data[1]]), 72); // block_length
        assert_eq!(
            u16::from_le_bytes([data[2], data[3]]),
            TEMPLATE_ORDER_UPDATE
        ); // template_id
        assert_eq!(u16::from_le_bytes([data[4], data[5]]), 1); // schema_id
        assert_eq!(u16::from_le_bytes([data[6], data[7]]), 0); // version

        // Verify message fields (read from byte 8 onward)
        assert_eq!(data[8], 1); // kind
        assert_eq!(
            u64::from_le_bytes([
                data[16], data[17], data[18], data[19], data[20], data[21], data[22], data[23]
            ]),
            77
        ); // sequence
        assert_eq!(
            u64::from_le_bytes([
                data[24], data[25], data[26], data[27], data[28], data[29], data[30], data[31]
            ]),
            12345
        ); // order_id
        assert_eq!(
            u64::from_le_bytes([
                data[32], data[33], data[34], data[35], data[36], data[37], data[38], data[39]
            ]),
            67890
        ); // client_order_id
    }

    // Test OrderUpdateMsg SBE decoding (client-side)
    #[test]
    fn test_orderupdate_sbe_decoding_with_header() {
        // Simulate received message from Aeron (with header)
        let mut data = vec![0u8; 80];

        // Header
        data[0..2].copy_from_slice(&72u16.to_le_bytes());
        data[2..4].copy_from_slice(&TEMPLATE_ORDER_UPDATE.to_le_bytes());
        data[4..6].copy_from_slice(&1u16.to_le_bytes());
        data[6..8].copy_from_slice(&0u16.to_le_bytes());

        // OrderUpdateMsg fields (starting at byte 8)
        data[8] = 1; // kind = ACCEPTED
        data[9] = 0; // reject_reason
        let sequence: u64 = 77;
        data[16..24].copy_from_slice(&sequence.to_le_bytes());
        let order_id: u64 = 12345;
        data[24..32].copy_from_slice(&order_id.to_le_bytes());
        let client_order_id: u64 = 67890;
        data[32..40].copy_from_slice(&client_order_id.to_le_bytes());
        let participant_id: u64 = 1;
        data[40..48].copy_from_slice(&participant_id.to_le_bytes());
        let fill_price: f64 = 50000.0;
        data[48..56].copy_from_slice(&fill_price.to_le_bytes());
        let fill_qty: f64 = 15.0;
        data[56..64].copy_from_slice(&fill_qty.to_le_bytes());
        let remaining_qty: f64 = 5.0;
        data[64..72].copy_from_slice(&remaining_qty.to_le_bytes());
        let timestamp: u64 = 1234567890;
        data[72..80].copy_from_slice(&timestamp.to_le_bytes());

        // Client-side parsing (skip header, read from byte 8)
        let kind = data[8];
        let sequence_parsed = u64::from_le_bytes(data[16..24].try_into().unwrap());
        let order_id_parsed = u64::from_le_bytes(data[24..32].try_into().unwrap());
        let client_order_id_parsed = u64::from_le_bytes(data[32..40].try_into().unwrap());
        let participant_id_parsed = u64::from_le_bytes(data[40..48].try_into().unwrap());
        let fill_price_parsed = f64::from_le_bytes(data[48..56].try_into().unwrap());
        let fill_qty_parsed = f64::from_le_bytes(data[56..64].try_into().unwrap());
        let remaining_qty_parsed = f64::from_le_bytes(data[64..72].try_into().unwrap());
        let timestamp_parsed = u64::from_le_bytes(data[72..80].try_into().unwrap());

        assert_eq!(kind, 1);
        assert_eq!(sequence_parsed, 77);
        assert_eq!(order_id_parsed, 12345);
        assert_eq!(client_order_id_parsed, 67890);
        assert_eq!(participant_id_parsed, 1);
        assert_eq!(fill_price_parsed, 50000.0);
        assert_eq!(fill_qty_parsed, 15.0);
        assert_eq!(remaining_qty_parsed, 5.0);
        assert_eq!(timestamp_parsed, 1234567890);
    }

    // Test Trade SBE encoding (with header): 8-byte header + 64-byte body = 72 bytes
    #[test]
    fn test_trade_sbe_encoding_with_header() {
        let msg = TradeNotification {
            sequence: 0,
            taker_order_id: 3,
            maker_order_id: 2,
            price: 50000.0,
            quantity: 15.0,
            side: 1, // SELL
            _pad: [0; 7],
            symbol: *b"ETH_USDT\0\0\0\0\0\0\0\0",
        };

        // Simulate server-side encoding
        let mut data = vec![0u8; 72]; // 8-byte header + 64-byte body

        // SBE Header
        data[0..2].copy_from_slice(&64u16.to_le_bytes());
        data[2..4].copy_from_slice(&TEMPLATE_TRADE_NOTIFICATION.to_le_bytes());
        data[4..6].copy_from_slice(&1u16.to_le_bytes());
        data[6..8].copy_from_slice(&0u16.to_le_bytes());

        // Copy TradeNotification
        let msg_bytes = unsafe {
            std::slice::from_raw_parts(&msg as *const TradeNotification as *const u8, 64)
        };
        data[8..72].copy_from_slice(msg_bytes);

        // Verify header
        assert_eq!(u16::from_le_bytes([data[0], data[1]]), 64);
        assert_eq!(
            u16::from_le_bytes([data[2], data[3]]),
            TEMPLATE_TRADE_NOTIFICATION
        );

        // Verify body
        let sequence = u64::from_le_bytes(data[8..16].try_into().unwrap());
        let taker_order_id = u64::from_le_bytes(data[16..24].try_into().unwrap());
        let maker_order_id = u64::from_le_bytes(data[24..32].try_into().unwrap());
        let price = f64::from_le_bytes(data[32..40].try_into().unwrap());
        let quantity = f64::from_le_bytes(data[40..48].try_into().unwrap());
        let side = data[48];

        assert_eq!(sequence, 0);
        assert_eq!(taker_order_id, 3);
        assert_eq!(maker_order_id, 2);
        assert_eq!(price, 50000.0);
        assert_eq!(quantity, 15.0);
        assert_eq!(side, 1);
    }

    // Test Trade SBE decoding (client-side): 8-byte header + 64-byte body = 72 bytes
    #[test]
    fn test_trade_sbe_decoding_with_header() {
        // Simulate received message
        let mut data = vec![0u8; 72];

        // Header
        data[0..2].copy_from_slice(&64u16.to_le_bytes());
        data[2..4].copy_from_slice(&TEMPLATE_TRADE_NOTIFICATION.to_le_bytes());
        data[4..6].copy_from_slice(&1u16.to_le_bytes());
        data[6..8].copy_from_slice(&0u16.to_le_bytes());

        // TradeNotification fields (starting at byte 8)
        let sequence: u64 = 0;
        data[8..16].copy_from_slice(&sequence.to_le_bytes());
        let taker_order_id: u64 = 3;
        data[16..24].copy_from_slice(&taker_order_id.to_le_bytes());
        let maker_order_id: u64 = 2;
        data[24..32].copy_from_slice(&maker_order_id.to_le_bytes());
        let price: f64 = 50000.0;
        data[32..40].copy_from_slice(&price.to_le_bytes());
        let quantity: f64 = 15.0;
        data[40..48].copy_from_slice(&quantity.to_le_bytes());
        data[48] = 1; // side = SELL
        // bytes 49..56 = _pad
        // bytes 56..72 = symbol
        let sym = b"ETH_USDT\0\0\0\0\0\0\0\0";
        data[56..72].copy_from_slice(sym);

        // Client-side parsing
        let sequence_parsed = u64::from_le_bytes(data[8..16].try_into().unwrap());
        let taker_order_id_parsed = u64::from_le_bytes(data[16..24].try_into().unwrap());
        let maker_order_id_parsed = u64::from_le_bytes(data[24..32].try_into().unwrap());
        let price_parsed = f64::from_le_bytes(data[32..40].try_into().unwrap());
        let quantity_parsed = f64::from_le_bytes(data[40..48].try_into().unwrap());
        let side_parsed = data[48];
        let symbol_parsed = &data[56..72];

        assert_eq!(sequence_parsed, 0);
        assert_eq!(taker_order_id_parsed, 3);
        assert_eq!(maker_order_id_parsed, 2);
        assert_eq!(price_parsed, 50000.0);
        assert_eq!(quantity_parsed, 15.0);
        assert_eq!(side_parsed, 1);
        assert_eq!(symbol_parsed, b"ETH_USDT\0\0\0\0\0\0\0\0");
    }

    // Test that message sizes are correct
    #[test]
    fn test_message_struct_sizes() {
        assert_eq!(std::mem::size_of::<NewOrderRequest>(), 64);
        assert_eq!(std::mem::size_of::<CancelOrderRequest>(), 24);
        assert_eq!(std::mem::size_of::<OrderUpdateMsg>(), 72);
        assert_eq!(std::mem::size_of::<TradeNotification>(), 64);
    }

    #[test]
    fn new_order_carries_a_trace_id_beside_the_liquidation_flag() {
        let base = NewOrderRequest {
            client_order_id: 1, participant_id: 2, price_ticks: 3, quantity_lots: 4,
            side: 0, time_in_force: 1, response_stream_id: 5, reduce_only: 0,
            _pad: [0; 9], symbol: [0; 16],
        };
        assert_eq!(base.trace_id(), 0);
        let traced = base.with_forced_liquidation().with_trace_id(-1_765_000_000_123_456_789);
        assert_eq!(traced.trace_id(), -1_765_000_000_123_456_789);
        // The flag byte is untouched and the struct keeps its size.
        assert!(traced.is_liquidation_ioc());
        assert_eq!(std::mem::size_of::<NewOrderRequest>(), 64);
        // An engine that predates the field reads the same body bytes as before.
        let bytes: [u8; 64] = unsafe { std::mem::transmute(traced) };
        assert_eq!(i64::from_le_bytes(bytes[40..48].try_into().unwrap()), -1_765_000_000_123_456_789);
        assert_eq!(bytes[39], 1);
    }

    #[test]
    fn test_order_request_response_stream_layout() {
        assert_eq!(
            std::mem::offset_of!(NewOrderRequest, response_stream_id),
            34
        );
        // reduce_only takes offset 38 (the first old _pad byte); _pad
        // shrank to [u8; 9] at 39; symbol stays at 48 (struct still 64B).
        assert_eq!(std::mem::offset_of!(NewOrderRequest, reduce_only), 38);
        assert_eq!(std::mem::offset_of!(NewOrderRequest, _pad), 39);
        assert_eq!(std::mem::offset_of!(NewOrderRequest, symbol), 48);
        assert_eq!(
            std::mem::offset_of!(CancelOrderRequest, response_stream_id),
            16
        );
        assert_eq!(std::mem::offset_of!(CancelOrderRequest, _pad), 20);

        let new_req = NewOrderRequest {
            client_order_id: 1,
            participant_id: 2,
            price_ticks: 3,
            quantity_lots: 4,
            side: 0,
            time_in_force: 1,
            response_stream_id: 203,
            reduce_only: 0,
            _pad: [0; 9],
            symbol: *b"BTC_USDT\0\0\0\0\0\0\0\0",
        };
        let new_bytes = unsafe {
            std::slice::from_raw_parts(
                &new_req as *const NewOrderRequest as *const u8,
                std::mem::size_of::<NewOrderRequest>(),
            )
        };
        assert_eq!(
            i32::from_le_bytes(new_bytes[34..38].try_into().unwrap()),
            203
        );
        assert_eq!(&new_bytes[48..64], b"BTC_USDT\0\0\0\0\0\0\0\0");

        let cancel_req = CancelOrderRequest {
            order_id: 1,
            participant_id: 2,
            response_stream_id: 204,
            _pad: [0; 4],
        };
        let cancel_bytes = unsafe {
            std::slice::from_raw_parts(
                &cancel_req as *const CancelOrderRequest as *const u8,
                std::mem::size_of::<CancelOrderRequest>(),
            )
        };
        assert_eq!(
            i32::from_le_bytes(cancel_bytes[16..20].try_into().unwrap()),
            204
        );
    }

    // Test full round-trip: create -> encode -> decode -> verify
    #[test]
    fn test_orderupdate_roundtrip() {
        let original = OrderUpdateMsg {
            kind: 2, // FILLED
            reject_reason: 0,
            exact_reason: 0,
            _pad1: [0; 5],
            sequence: 123,
            order_id: 999,
            client_order_id: 888,
            participant_id: 777,
            fill_price: 49999.5,
            fill_qty: 20.5,
            remaining_qty: 0.0,
            timestamp: 9876543210,
        };

        // Encode
        let mut encoded = [0u8; 80];
        sbe::encode_order_update(&original, &mut encoded).unwrap();

        // Decode
        let kind = encoded[8];
        let sequence = u64::from_le_bytes(encoded[16..24].try_into().unwrap());
        let order_id = u64::from_le_bytes(encoded[24..32].try_into().unwrap());
        let client_order_id = u64::from_le_bytes(encoded[32..40].try_into().unwrap());
        let participant_id = u64::from_le_bytes(encoded[40..48].try_into().unwrap());
        let fill_price = f64::from_le_bytes(encoded[48..56].try_into().unwrap());
        let fill_qty = f64::from_le_bytes(encoded[56..64].try_into().unwrap());
        let remaining_qty = f64::from_le_bytes(encoded[64..72].try_into().unwrap());
        let timestamp = u64::from_le_bytes(encoded[72..80].try_into().unwrap());

        // Verify
        assert_eq!(kind, 2);
        assert_eq!(sequence, 123);
        assert_eq!(order_id, 999);
        assert_eq!(client_order_id, 888);
        assert_eq!(participant_id, 777);
        assert_eq!(fill_price, 49999.5);
        assert_eq!(fill_qty, 20.5);
        assert_eq!(remaining_qty, 0.0);
        assert_eq!(timestamp, 9876543210);
    }
}

/// Wire compatibility: frames byte-identical to what the a04960b code (the
/// last version before the model codes) produced. Engine and OMS upgrade
/// independently, so these bytes must never change.
#[cfg(test)]
mod wire_compat_golden {
    use crate::wire::sbe::*;
    use lightning_model::{Side, TimeInForce};

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Captured from a04960b: `encode_new_order` of the request below with the
    /// side / TIF bytes its OMS builders wrote (buy 0, sell 1; GTC 0 .. PostOnly 3).
    const OLD_NEW_ORDER_FRAMES: [(Side, TimeInForce, &str); 8] = [
        (
            Side::Buy,
            TimeInForce::GTC,
            "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000000e9030000000000000000000000004254435f555344540000000000000000",
        ),
        (
            Side::Buy,
            TimeInForce::IOC,
            "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000001e9030000000000000000000000004254435f555344540000000000000000",
        ),
        (
            Side::Buy,
            TimeInForce::FOK,
            "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000002e9030000000000000000000000004254435f555344540000000000000000",
        ),
        (
            Side::Buy,
            TimeInForce::PostOnly,
            "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000003e9030000000000000000000000004254435f555344540000000000000000",
        ),
        (
            Side::Sell,
            TimeInForce::GTC,
            "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000100e9030000000000000000000000004254435f555344540000000000000000",
        ),
        (
            Side::Sell,
            TimeInForce::IOC,
            "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000101e9030000000000000000000000004254435f555344540000000000000000",
        ),
        (
            Side::Sell,
            TimeInForce::FOK,
            "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000102e9030000000000000000000000004254435f555344540000000000000000",
        ),
        (
            Side::Sell,
            TimeInForce::PostOnly,
            "400001000100000008070605040302012a00000000000000404b4c00000000007b000000000000000103e9030000000000000000000000004254435f555344540000000000000000",
        ),
    ];

    /// Captured from a04960b: `encode_trade_notification`, taker side 0 / 1.
    const OLD_TRADE_BUY: &str = "400014000100000009000000000000000a000000000000000b000000000000000000000000205940000000000000004000000000000000004254435f555344540000000000000000";
    const OLD_TRADE_SELL: &str = "400014000100000009000000000000000a000000000000000b000000000000000000000000205940000000000000004001000000000000004254435f555344540000000000000000";

    fn request(side: Side, tif: TimeInForce) -> NewOrderRequest {
        NewOrderRequest {
            client_order_id: 0x0102_0304_0506_0708,
            participant_id: 42,
            price_ticks: 5_000_000,
            quantity_lots: 123,
            side: side_to_wire(side),
            time_in_force: tif_to_wire(tif),
            response_stream_id: 1001,
            reduce_only: 0,
            _pad: [0; 9],
            symbol: *b"BTC_USDT\0\0\0\0\0\0\0\0",
        }
    }

    #[test]
    fn new_order_frames_match_the_old_bytes() {
        for (side, tif, old) in OLD_NEW_ORDER_FRAMES {
            let mut buf = [0u8; 72];
            encode_new_order(&request(side, tif), &mut buf).unwrap();
            assert_eq!(hex(&buf), old, "{side:?} {tif:?}");
        }
    }

    #[test]
    fn old_new_order_frames_decode_to_the_same_side_and_tif() {
        for (side, tif, old) in OLD_NEW_ORDER_FRAMES {
            let bytes: Vec<u8> = (0..old.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&old[i..i + 2], 16).unwrap())
                .collect();
            let req = decode_new_order(&bytes).expect("old frame decodes");
            assert_eq!(side_from_wire(req.side), Some(side));
            assert_eq!(tif_from_wire(req.time_in_force), Some(tif));
        }
    }

    #[test]
    fn trade_notification_side_byte_is_the_old_value() {
        for (side, old) in [(Side::Buy, OLD_TRADE_BUY), (Side::Sell, OLD_TRADE_SELL)] {
            let t = TradeNotification {
                sequence: 9,
                taker_order_id: 10,
                maker_order_id: 11,
                price: 100.5,
                quantity: 2.0,
                side: side_to_wire(side),
                _pad: [0; 7],
                symbol: *b"BTC_USDT\0\0\0\0\0\0\0\0",
            };
            let mut buf = [0u8; 72];
            encode_trade_notification(&t, &mut buf).unwrap();
            assert_eq!(hex(&buf), old, "{side:?}");
        }
    }

    /// Captured from 4a14f3f (before the taker trade id): `encode_order_update`
    /// of every constructor with sequence 7, order 0x11, client order /
    /// maker 0x22 / 0x55, participant 0x33, ts 0x44.
    const OLD_ORDER_UPDATE_FRAMES: [&str; 6] = [
        "48000f0001000000010000000000000007000000000000001100000000000000220000000000000033000000000000000000000000000000000000000000000000000000000000004400000000000000",
        "48000f0001000000020000000000000007000000000000001100000000000000220000000000000033000000000000000000000000205940000000000000004000000000000000004400000000000000",
        "48000f0001000000030000000000000007000000000000001100000000000000220000000000000033000000000000000000000000205940000000000000004000000000000008404400000000000000",
        "48000f0001000000040000000000000007000000000000001100000000000000220000000000000033000000000000000000000000000000000000000000084000000000000000004400000000000000",
        "48000f000100000005071c000000000007000000000000000000000000000000220000000000000033000000000000000000000000000000000000000000000000000000000000004400000000000000",
        "48000f0001000000060000000000000007000000000000001100000000000000550000000000000033000000000000000000000000205940000000000000004000000000000000004400000000000000",
    ];

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn encode(msg: &crate::OrderUpdateMsg) -> String {
        let mut buf = [0u8; 80];
        assert_eq!(encode_order_update(msg, &mut buf), Ok(80));
        hex(&buf)
    }

    #[test]
    fn order_update_frames_of_every_other_kind_match_the_old_bytes() {
        use crate::OrderUpdateMsg as M;
        let frames = [
            M::accepted(0x11, 0x22, 0x33, 0x44),
            M::filled(0x11, 0x22, 0x33, 100.5, 2.0, 0x44),
            M::partial_fill(0x11, 0x22, 0x33, 100.5, 2.0, 3.0, 0x44),
            M::cancelled(0x11, 0x22, 0x33, 3.0, 0x44),
            M::rejected(
                0x22,
                0x33,
                lightning_model::OrderReason::PriceOutOfBand,
                0x44,
            ),
        ];
        for (msg, old) in frames.iter().zip(OLD_ORDER_UPDATE_FRAMES) {
            assert_eq!(encode(&msg.with_sequence(7)), old, "kind {}", { msg.kind });
            let back = decode_order_update(&unhex(old)).expect("old frame decodes");
            assert_eq!(
                back.taker_trade_id(),
                None,
                "only kind 6 carries a trade id"
            );
        }
    }

    #[test]
    fn old_taker_execution_frame_has_no_trade_id() {
        let old =
            decode_order_update(&unhex(OLD_ORDER_UPDATE_FRAMES[5])).expect("old frame decodes");
        assert_eq!(
            old.kind(),
            Some(lightning_model::OrderUpdateKind::TakerExecution)
        );
        assert_eq!(old.taker_trade_id(), None);
        let (taker, maker, price, qty) = (
            old.order_id,
            old.client_order_id,
            old.fill_price,
            old.fill_qty,
        );
        assert_eq!((taker, maker, price, qty), (0x11, 0x55, 100.5, 2.0));
    }

    #[test]
    fn new_taker_execution_frame_differs_from_the_old_only_in_the_trade_id_slot() {
        let msg =
            crate::OrderUpdateMsg::taker_execution(0x11, 0x55, 0x33, 100.5, 2.0, 0x44, 0x0102_0304)
                .with_sequence(7);
        let new = unhex(&encode(&msg));
        let mut old = unhex(OLD_ORDER_UPDATE_FRAMES[5]);
        // Header 8 + body 56..64 = frame bytes 64..72.
        assert_eq!(old[64..72], [0; 8], "old engines write 0.0 there");
        old[64..72].copy_from_slice(&0x0102_0304u64.to_le_bytes());
        assert_eq!(new, old);
        assert_eq!(
            decode_order_update(&new).unwrap().taker_trade_id(),
            Some(0x0102_0304)
        );
    }

    #[test]
    fn unknown_wire_codes_do_not_decode() {
        assert_eq!(side_from_wire(2), None);
        assert_eq!(side_from_wire(255), None);
        assert_eq!(tif_from_wire(4), None);
        assert_eq!(tif_from_wire(255), None);
    }
}
