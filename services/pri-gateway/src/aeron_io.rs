use super::*;

pub(super) fn run_sender(
    gateway: &Gateway,
    shard_count: u16,
    ready: oneshot::Sender<()>,
) -> Result<()> {
    let client = AeronClient::new(&aeron_dir())?;
    let publications = (0..shard_count)
        .map(|shard| OmsPublication::new(&client, oms_command_stream(shard)))
        .collect::<Result<Vec<_>, _>>()?;
    ready.send(()).ok();

    let mut idle = Idle::from_env("GATEWAY_AERON_SPIN");
    let mut pending = None;
    loop {
        client.do_work();
        let did_work = gateway.send_commands(&mut pending, |shard, frame| {
            publications[usize::from(shard)].publish(frame)
        })?;
        idle.idle(did_work);
    }
}

pub(super) fn run_receiver(gateway: Arc<Gateway>, ready: oneshot::Sender<()>) -> Result<()> {
    let client = AeronClient::new(&aeron_dir())?;
    let mut replies = subscribe(&client, gateway_reply_stream(gateway.id), move |bytes| {
        if let Ok(frame) = Frame::decode(bytes) {
            match frame.kind() {
                FrameKind::RestReply => {
                    gateway.complete_rest(frame.route(), frame.payload().to_vec())
                }
                FrameKind::Heartbeat => gateway.heartbeat(&frame),
                FrameKind::SubscriptionApplied => gateway.applied(&frame),
                FrameKind::RequestReply | FrameKind::PrivateEvent | FrameKind::UserEvent => {
                    if frame.trace_id() != 0 {
                        let ack = trace::order_timings() && frame.payload().first() == Some(&ws_sbe::ORDER_SUBMITTED);
                        trace::record(if ack { trace::MS_GW_ACK_RECV } else { trace::MS_GW_REPLY_RECV }, frame.trace_id());
                    }
                    if frame.kind() == FrameKind::UserEvent {
                        gateway.fanout(&frame);
                    } else {
                        gateway.reply_traced(
                            frame.route(),
                            frame.payload().to_vec(),
                            frame.trace_id(),
                        )
                    }
                }
                _ => {}
            }
        }
    })?;
    ready.send(()).ok();
    let mut idle = Idle::from_env("GATEWAY_AERON_SPIN");
    loop {
        client.do_work();
        idle.idle(replies.poll() > 0);
    }
}
