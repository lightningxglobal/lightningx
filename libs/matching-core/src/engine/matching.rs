use super::*;

impl MatchingEngine {
    // ===== Task 9: Match Order Logic =====

    /// 撮合订单（关键热路径，使用持久化缓存优化最优价格查询）
    #[inline]
    pub(super) fn match_order(&mut self, order: Order) -> OrderResult<QuantityLots> {
        let mut filled: QuantityLots = 0;
        self.affected_makers_buf.clear();
        self.fills_buf.clear();

        // 使用本地变量而非大结构体字段(缓存友好)
        let mut trade_indices: SmallVec<[usize; 64]> = SmallVec::new();
        // Only build TradeEvents when a consumer is wired up. The engine works in
        // integer tick/lot space and has no SymbolRules reference, so price/quantity
        // here would be raw integers (e.g. 7_589_360) not actual values (75893.60).
        let has_trade_sender = self.trade_event_sender.is_some();
        let mut trade_events: SmallVec<[TradeEvent; 128]> = SmallVec::new();

        // 外层循环：获取最优对手价
        loop {
            if filled >= order.quantity_lots {
                break;
            }

            // 获取缓存的最优价格（如果无效则自动查询下一个最优价）
            let best_price = {
                let opposite_book = match order.side {
                    Side::Buy => &mut self.sell_book,
                    Side::Sell => &mut self.buy_book,
                };

                match opposite_book.get_best_price() {
                    Some(price) => {
                        // 验证价格级别存在且检查价格是否匹配
                        if opposite_book.get_node_at_price(price).is_some() {
                            // 市价单直接吃穿所有价位，限价单检查价格匹配
                            let price_matches = order.is_market
                                || match order.side {
                                    Side::Buy => order.price_ticks >= price,
                                    Side::Sell => order.price_ticks <= price,
                                };

                            if !price_matches {
                                break;
                            }

                            Some(price)
                        } else {
                            None
                        }
                    }
                    None => None,
                }
            };

            let best_price = match best_price {
                Some(p) => p,
                None => break,
            };

            // 内层循环：在同一价格级别内批量成交，减少 best_with_orders() 调用
            loop {
                if filled >= order.quantity_lots {
                    break;
                }

                // 从对手订单簿获取最优价格级别的第一个订单ID
                let (counter_list_node_idx, counter_order_id) = {
                    let opposite_book = match order.side {
                        Side::Buy => &mut self.sell_book,
                        Side::Sell => &mut self.buy_book,
                    };

                    match opposite_book.get_node_mut(best_price) {
                        Some(node) => {
                            if let Some(node_idx) = node.orders.front() {
                                let list_pool = opposite_book.get_list_pool();
                                if let Some(list_node) = list_pool.get(node_idx) {
                                    (node_idx, list_node.order_id)
                                } else {
                                    break;
                                }
                            } else {
                                break;
                            }
                        }
                        None => break,
                    }
                };

                let counter_order = match self.orders.get(&counter_order_id) {
                    Some(&location) => {
                        match self.pools.orders.get(location.order_pool_idx) {
                            Some(o) => *o,
                            None => {
                                // Pool slot invalid: stale entry. Clean up and try next.
                                let opp = match order.side {
                                    Side::Buy => &mut self.sell_book,
                                    Side::Sell => &mut self.buy_book,
                                };
                                let _ = opp.remove_order_and_empty_level(
                                    best_price,
                                    counter_order_id,
                                    counter_list_node_idx,
                                );
                                self.orders.remove(&counter_order_id);
                                continue;
                            }
                        }
                    }
                    None => {
                        // ID in price-level list but not in self.orders (zombie from failed cancel).
                        // Remove the stale list entry and continue to the next order.
                        let opp = match order.side {
                            Side::Buy => &mut self.sell_book,
                            Side::Sell => &mut self.buy_book,
                        };
                        let _ = opp.remove_order_and_empty_level(
                            best_price,
                            counter_order_id,
                            counter_list_node_idx,
                        );
                        continue;
                    }
                };

                // 计算成交数量
                let order_remaining = order.quantity_lots - filled;
                let counter_remaining = counter_order.remaining_lots();

                // Defensive guard: remaining_lots() is pure integer arithmetic
                // (quantity_lots - filled_lots), so this can only trip if a bug
                // elsewhere left filled_lots >= quantity_lots while the order is
                // still resting in the book. Remove the inconsistent entry
                // rather than matching against a zero/negative quantity.
                if counter_remaining <= 0 {
                    let opp = match order.side {
                        Side::Buy => &mut self.sell_book,
                        Side::Sell => &mut self.buy_book,
                    };
                    let _ = opp.remove_order_and_empty_level(
                        best_price,
                        counter_order_id,
                        counter_list_node_idx,
                    );
                    if let Some(location) = self.orders.remove(&counter_order_id) {
                        self.pools.orders.release(location.order_pool_idx);
                    }
                    continue;
                }

                let trade_lots = order_remaining.min(counter_remaining);

                // 收集被修改的 maker ID 及成交明细
                self.affected_makers_buf.push(counter_order_id);
                self.fills_buf
                    .push((counter_order_id, best_price, trade_lots));

                // 更新订单状态
                {
                    if let Some(location) = self.orders.get(&order.id) {
                        if let Some(o) = self.pools.orders.get_mut(location.order_pool_idx) {
                            o.filled_lots += trade_lots;
                        }
                    }
                    if let Some(location) = self.orders.get(&counter_order_id) {
                        if let Some(o) = self.pools.orders.get_mut(location.order_pool_idx) {
                            o.filled_lots += trade_lots;
                        }
                    }
                }
                {
                    let opposite_book = match order.side {
                        Side::Buy => &mut self.sell_book,
                        Side::Sell => &mut self.buy_book,
                    };
                    let _ = opposite_book.reduce_order_quantity_at_level(
                        best_price,
                        counter_order_id,
                        counter_list_node_idx,
                        trade_lots,
                    );
                }

                filled += trade_lots;

                // 从对象池获取Trade（减少allocation churn）
                let trade_idx = self.pools.trades.acquire();

                // 初始化Trade内容
                {
                    if let Some(trade) = self.pools.trades.get_mut(trade_idx) {
                        trade.taker_id = order.id;
                        trade.maker_id = counter_order_id;
                        trade.price_ticks = best_price;
                        trade.quantity_lots = trade_lots;
                    }
                }

                // 存储Trade索引
                trade_indices.push(trade_idx);

                self.publish_event(&MatchingEvent::Trade {
                    taker_order_id: order.id,
                    maker_order_id: counter_order_id,
                    price_ticks: best_price,
                    quantity_lots: trade_lots,
                    timestamp: order.timestamp,
                });

                self.trade_sequence += 1;
                if has_trade_sender {
                    trade_events.push(TradeEvent::new(
                        self.trade_sequence,
                        order.id,
                        counter_order_id,
                        order.timestamp,
                        best_price as f64, // raw ticks — caller must convert via SymbolRules
                        trade_lots as f64, // raw lots — caller must convert via SymbolRules
                        order.side,
                        order.id,
                        counter_order_id,
                    ));
                }

                // 检查对手订单是否完全成交
                if let Some(&location) = self.orders.get(&counter_order_id) {
                    if let Some(counter) = self.pools.orders.get(location.order_pool_idx) {
                        if counter.is_filled() {
                            let opposite_book = match order.side {
                                Side::Buy => &mut self.sell_book,
                                Side::Sell => &mut self.buy_book,
                            };
                            let _ = opposite_book.remove_order_and_empty_level(
                                best_price,
                                counter_order_id,
                                location.list_node_idx,
                            );
                            // 从orders HashMap中移除并释放池索引
                            if let Some(location) = self.orders.remove(&counter_order_id) {
                                self.pools.orders.release(location.order_pool_idx);
                            }
                        }
                    }
                }
            }

            // 内层循环退出后，下次调用get_best_price()会自动检测缓存的价格级别是否仍有订单
        }

        // 撮合完成后，批量发送所有交易事件到ring buffer
        if let Some(ref mut sender) = self.trade_event_sender {
            for trade_event in trade_events.iter() {
                let _ = sender.push(*trade_event);
            }
        }

        // 释放Trade对象回池
        for trade_idx in trade_indices.iter() {
            self.pools.trades.release(*trade_idx);
        }

        Ok(filled)
    }

    /// 批量撮合多个订单（最多40个），共享TradeEvent批处理以提升性能
    /// 所有订单的TradeEvent被收集到一个batch中，最后一次性发送
    ///
    /// Benchmarks only — not for a publishing engine: it consumes trade ids
    /// (`trade_sequence`) without reporting `first_trade_id`, so its fills
    /// cannot be published with their ids. Use `place_order(s)`.
    #[inline]
    pub fn match_orders_batch(
        &mut self,
        orders: SmallVec<[Order; 40]>,
    ) -> OrderResult<SmallVec<[(QuantityLots, Vec<Trade>); 40]>> {
        let mut results: SmallVec<[(QuantityLots, Vec<Trade>); 40]> = SmallVec::new();
        let has_trade_sender = self.trade_event_sender.is_some();
        let mut all_trade_events: SmallVec<[TradeEvent; 256]> = SmallVec::new();

        // 处理每个订单，收集所有TradeEvent到共享的batch中
        for order in orders.into_iter() {
            let (mut filled, mut trade_indices): (QuantityLots, SmallVec<[usize; 64]>) =
                (0, SmallVec::new());

            // 外层循环：获取最优对手价
            loop {
                if filled >= order.quantity_lots {
                    break;
                }

                // 获取最优价格
                let best_price = {
                    let opposite_book = match order.side {
                        Side::Buy => &mut self.sell_book,
                        Side::Sell => &mut self.buy_book,
                    };

                    match opposite_book.get_best_price() {
                        Some(price) => {
                            if opposite_book.get_node_at_price(price).is_some() {
                                let price_matches = order.is_market
                                    || match order.side {
                                        Side::Buy => order.price_ticks >= price,
                                        Side::Sell => order.price_ticks <= price,
                                    };
                                if !price_matches {
                                    break;
                                }
                                Some(price)
                            } else {
                                None
                            }
                        }
                        None => None,
                    }
                };

                let best_price = match best_price {
                    Some(p) => p,
                    None => break,
                };

                // 内层循环：在同一价格级别内成交
                loop {
                    if filled >= order.quantity_lots {
                        break;
                    }

                    let (counter_list_node_idx, counter_order_id) = {
                        let opposite_book = match order.side {
                            Side::Buy => &mut self.sell_book,
                            Side::Sell => &mut self.buy_book,
                        };

                        match opposite_book.get_node_mut(best_price) {
                            Some(node) => {
                                if let Some(node_idx) = node.orders.front() {
                                    let list_pool = opposite_book.get_list_pool();
                                    if let Some(list_node) = list_pool.get(node_idx) {
                                        (node_idx, list_node.order_id)
                                    } else {
                                        break;
                                    }
                                } else {
                                    break;
                                }
                            }
                            None => break,
                        }
                    };

                    let counter_order = match self.orders.get(&counter_order_id) {
                        Some(&location) => match self.pools.orders.get(location.order_pool_idx) {
                            Some(o) => *o,
                            None => {
                                let opp = match order.side {
                                    Side::Buy => &mut self.sell_book,
                                    Side::Sell => &mut self.buy_book,
                                };
                                let _ = opp.remove_order_and_empty_level(
                                    best_price,
                                    counter_order_id,
                                    counter_list_node_idx,
                                );
                                self.orders.remove(&counter_order_id);
                                continue;
                            }
                        },
                        None => {
                            let opp = match order.side {
                                Side::Buy => &mut self.sell_book,
                                Side::Sell => &mut self.buy_book,
                            };
                            let _ = opp.remove_order_and_empty_level(
                                best_price,
                                counter_order_id,
                                counter_list_node_idx,
                            );
                            continue;
                        }
                    };

                    let order_remaining = order.quantity_lots - filled;
                    let counter_remaining = counter_order.remaining_lots();

                    if counter_remaining <= 0 {
                        let opp = match order.side {
                            Side::Buy => &mut self.sell_book,
                            Side::Sell => &mut self.buy_book,
                        };
                        let _ = opp.remove_order_and_empty_level(
                            best_price,
                            counter_order_id,
                            counter_list_node_idx,
                        );
                        if let Some(location) = self.orders.remove(&counter_order_id) {
                            self.pools.orders.release(location.order_pool_idx);
                        }
                        continue;
                    }

                    let trade_lots = order_remaining.min(counter_remaining);

                    // 更新订单状态
                    {
                        if let Some(location) = self.orders.get(&order.id) {
                            if let Some(o) = self.pools.orders.get_mut(location.order_pool_idx) {
                                o.filled_lots += trade_lots;
                            }
                        }
                        if let Some(location) = self.orders.get(&counter_order_id) {
                            if let Some(o) = self.pools.orders.get_mut(location.order_pool_idx) {
                                o.filled_lots += trade_lots;
                            }
                        }
                    }
                    {
                        let opposite_book = match order.side {
                            Side::Buy => &mut self.sell_book,
                            Side::Sell => &mut self.buy_book,
                        };
                        let _ = opposite_book.reduce_order_quantity_at_level(
                            best_price,
                            counter_order_id,
                            counter_list_node_idx,
                            trade_lots,
                        );
                    }

                    filled += trade_lots;

                    let trade_idx = self.pools.trades.acquire();

                    {
                        if let Some(trade) = self.pools.trades.get_mut(trade_idx) {
                            trade.taker_id = order.id;
                            trade.maker_id = counter_order_id;
                            trade.price_ticks = best_price;
                            trade.quantity_lots = trade_lots;
                        }
                    }

                    trade_indices.push(trade_idx);

                    self.trade_sequence += 1;
                    if has_trade_sender {
                        all_trade_events.push(TradeEvent::new(
                            self.trade_sequence,
                            order.id,
                            counter_order_id,
                            order.timestamp,
                            best_price as f64, // raw ticks — caller must convert via SymbolRules
                            trade_lots as f64, // raw lots — caller must convert via SymbolRules
                            order.side,
                            order.id,
                            counter_order_id,
                        ));
                    }

                    if let Some(&location) = self.orders.get(&counter_order_id) {
                        if let Some(counter) = self.pools.orders.get(location.order_pool_idx) {
                            if counter.is_filled() {
                                let opposite_book = match order.side {
                                    Side::Buy => &mut self.sell_book,
                                    Side::Sell => &mut self.buy_book,
                                };
                                let _ = opposite_book.remove_order_and_empty_level(
                                    best_price,
                                    counter_order_id,
                                    location.list_node_idx,
                                );
                                // 从orders HashMap中移除并释放池索引
                                if let Some(location) = self.orders.remove(&counter_order_id) {
                                    self.pools.orders.release(location.order_pool_idx);
                                }
                            }
                        }
                    }
                }
            }

            // 构造该订单的trade结果
            let mut result_trades = Vec::with_capacity(trade_indices.len());
            for trade_idx in trade_indices.iter() {
                if let Some(trade) = self.pools.trades.get(*trade_idx) {
                    result_trades.push(*trade);
                }
                self.pools.trades.release(*trade_idx);
            }

            // 关键：如果有剩余，加入订单簿（允许批次内后续订单与其匹配）
            if filled < order.quantity_lots {
                let mut remaining_order = order;
                remaining_order.filled_lots = filled;

                // Acquire and initialize the order slot before linking the order
                // into its price-level list.
                let pool_idx = self.pools.orders.acquire();

                if let Some(o) = self.pools.orders.get_mut(pool_idx) {
                    *o = remaining_order;
                }

                let book = match remaining_order.side {
                    Side::Buy => &mut self.buy_book,
                    Side::Sell => &mut self.sell_book,
                };

                let list_node_idx = match book.add_order_at_level(
                    remaining_order.price_ticks,
                    remaining_order.id,
                    remaining_order.quantity_lots - remaining_order.filled_lots,
                ) {
                    Ok(idx) => idx,
                    Err(_) => {
                        self.pools.orders.release(pool_idx);
                        return Err(MatchingEngineError::NodePoolExhausted);
                    }
                };

                self.orders.insert(
                    remaining_order.id,
                    OrderLocation {
                        order_pool_idx: pool_idx,
                        list_node_idx,
                    },
                );
            }

            results.push((filled, result_trades));
        }

        // 所有订单处理完毕，批量发送所有TradeEvent到ring buffer
        if let Some(ref mut sender) = self.trade_event_sender {
            let num_events = all_trade_events.len();

            // 优先使用write_chunk()批量写入
            let should_fallback = if let Ok(mut chunk) = sender.write_chunk(num_events) {
                // 批量写入所有events到ring buffer
                let (s1, s2) = chunk.as_mut_slices();
                let mut idx = 0;

                // 写入第一段
                for slot in s1.iter_mut() {
                    if idx < num_events {
                        *slot = all_trade_events[idx];
                        idx += 1;
                    }
                }

                // 写入第二段（环形缓冲区的环绕部分）
                for slot in s2.iter_mut() {
                    if idx < num_events {
                        *slot = all_trade_events[idx];
                        idx += 1;
                    }
                }
                chunk.commit(num_events); // 提交所有写入的slots
                false
            } else {
                true
            };

            // 如果批量写入失败，逐个push
            if should_fallback {
                for event in all_trade_events.iter() {
                    let _ = sender.push(*event);
                }
            }
        }

        self.maybe_sample_depth();
        Ok(results)
    }
}
