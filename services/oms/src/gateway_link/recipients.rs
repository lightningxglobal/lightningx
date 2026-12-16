use super::*;
use smallvec::SmallVec;

// Only the reply thread touches these maps. Keep the common single gateway inline.
#[derive(Default)]
pub(super) struct Recipients {
    active: HashMap<i64, SmallVec<[(RequestRoute, u8); 1]>>,
    revisions: HashMap<u16, HashMap<i64, u64>>,
}

impl Recipients {
    pub(super) fn targets(
        &self,
        user: i64,
        channel: u8,
    ) -> impl Iterator<Item = RequestRoute> + '_ {
        self.active
            .get(&user)
            .into_iter()
            .flatten()
            .filter_map(move |&(route, mask)| (mask & channel != 0).then_some(route))
    }

    pub(super) fn set(&mut self, route: RequestRoute, mask: u8) -> bool {
        let user = route.user_id();
        let id = route.gateway_id();
        let revision = self
            .revisions
            .entry(id)
            .or_default()
            .entry(user)
            .or_default();
        if *revision >= route.request_id() {
            return *revision == route.request_id();
        }
        *revision = route.request_id();
        let list = self.active.entry(user).or_default();
        list.retain(|(r, _)| r.gateway_id() != id);
        if mask != 0 {
            list.push((route, mask));
        }
        if list.is_empty() {
            self.active.remove(&user);
        }
        true
    }

    pub(super) fn refresh(
        &self,
        user: i64,
        registry: &UserTxRegistry,
        queue: &Arc<ArrayQueue<QueuedReply>>,
    ) {
        if let Some(routes) = self.active.get(&user) {
            if registry.get(user).is_none() {
                registry.register_sender(
                    user,
                    WsReplySender::Oms {
                        target: ReplyTarget::User(user),
                        queue: queue.clone(),
                    },
                );
            }
            registry.set_channels(user, routes.iter().fold(0, |mask, r| mask | r.1));
        } else {
            registry.unregister(user);
        }
    }

    pub(super) fn remove_gateway(
        &mut self,
        id: u16,
        registry: &UserTxRegistry,
        queue: &Arc<ArrayQueue<QueuedReply>>,
    ) {
        if let Some(users) = self.revisions.remove(&id) {
            for user in users.into_keys() {
                if let Some(list) = self.active.get_mut(&user) {
                    let len = list.len();
                    list.retain(|(r, _)| r.gateway_id() != id);
                    if list.len() == len {
                        continue;
                    }
                    if list.is_empty() {
                        self.active.remove(&user);
                    }
                    self.refresh(user, registry, queue);
                }
            }
        }
    }
}
