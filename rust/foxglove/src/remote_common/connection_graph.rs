//! Connection graph types shared between the WebSocket and remote access modules.

use std::collections::{HashMap, HashSet};

use super::ClientId;
use crate::protocol::common::server::connection_graph_update::{
    AdvertisedService, ConnectionGraphUpdate, PublishedTopic, SubscribedTopic,
};

/// A HashMap where the keys are the topic or service name and the value is a set of string ids.
type MapOfSets = HashMap<String, HashSet<String>>;

/// A connection graph describing a topology of subscribers, publishers, topics, and services.
///
/// Connection graph data can be published with
/// [publish_connection_graph][crate::WebSocketServerHandle::publish_connection_graph], and
/// visualized in the Foxglove [Topic Graph panel].
///
/// [Topic Graph panel]: https://docs.foxglove.dev/docs/visualization/panels/topic-graph
#[derive(Debug, Default, Clone)]
pub struct ConnectionGraph {
    /// A map of active topic names to the set of string publisher ids.
    published_topics: MapOfSets,
    /// A map of active topic names to the set of string subscriber ids.
    subscribed_topics: MapOfSets,
    /// A map of active service names to the set of string provider ids.
    advertised_services: MapOfSets,
    /// A set of subscribers.
    subscribers: HashSet<ClientId>,
}

impl ConnectionGraph {
    /// Create a new, empty connection graph.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set a published topic and its associated publisher ids.
    ///
    /// Overwrites any existing topic with the same name.
    pub fn set_published_topic(
        &mut self,
        topic: impl Into<String>,
        publisher_ids: impl IntoIterator<Item = impl Into<String>>,
    ) {
        self.published_topics.insert(
            topic.into(),
            HashSet::from_iter(publisher_ids.into_iter().map(|id| id.into())),
        );
    }

    /// Set a subscribed topic and its associated subscriber ids.
    ///
    /// Overwrites any existing topic with the same name.
    pub fn set_subscribed_topic(
        &mut self,
        topic: impl Into<String>,
        subscriber_ids: impl IntoIterator<Item = impl Into<String>>,
    ) {
        self.subscribed_topics.insert(
            topic.into(),
            HashSet::from_iter(subscriber_ids.into_iter().map(|id| id.into())),
        );
    }

    /// Set an advertised service and its associated provider ids.
    ///
    /// Overwrites any existing service with the same name.
    pub fn set_advertised_service(
        &mut self,
        service: impl Into<String>,
        provider_ids: impl IntoIterator<Item = impl Into<String>>,
    ) {
        self.advertised_services.insert(
            service.into(),
            HashSet::from_iter(provider_ids.into_iter().map(|id| id.into())),
        );
    }

    /// Adds a connection graph subscription for the client.
    ///
    /// Returns false if this client is already subscribed.
    pub(crate) fn add_subscriber(&mut self, client_id: ClientId) -> bool {
        self.subscribers.insert(client_id)
    }

    /// Removes a connection graph subscription for the client.
    ///
    /// Returns false if this client is already unsubscribed.
    pub(crate) fn remove_subscriber(&mut self, client_id: ClientId) -> bool {
        self.subscribers.remove(&client_id)
    }

    /// Removes all subscribers.
    #[cfg(feature = "remote-access")]
    pub(crate) fn clear_subscribers(&mut self) {
        self.subscribers.clear();
    }

    /// Returns true if the graph has subscribers.
    pub(crate) fn has_subscribers(&self) -> bool {
        !self.subscribers.is_empty()
    }

    /// Returns true if the client is a subscriber.
    pub(crate) fn is_subscriber(&self, client_id: ClientId) -> bool {
        self.subscribers.contains(&client_id)
    }

    /// Computes a diff of this connection graph against the other.
    pub(crate) fn diff(&self, other: &ConnectionGraph) -> ConnectionGraphUpdate {
        let mut diff = ConnectionGraphUpdate::default();

        // Get new or changed published topics
        for (name, publisher_ids) in &other.published_topics {
            if let Some(self_publisher_ids) = self.published_topics.get(name)
                && self_publisher_ids == publisher_ids
            {
                // No change
                continue;
            }

            diff.published_topics.push(PublishedTopic {
                name: name.clone(),
                publisher_ids: publisher_ids.iter().cloned().collect(),
            });
        }

        // Topics that lost all publishers but still have subscribers are not removed, so send an
        // empty publisher list to clear the previous publishers.
        for name in self.published_topics.keys() {
            if !other.published_topics.contains_key(name)
                && other.subscribed_topics.contains_key(name)
            {
                diff.published_topics.push(PublishedTopic {
                    name: name.clone(),
                    publisher_ids: vec![],
                });
            }
        }

        // Get new or changed subscribed topics
        for (name, subscriber_ids) in &other.subscribed_topics {
            if let Some(self_subscriber_ids) = self.subscribed_topics.get(name)
                && self_subscriber_ids == subscriber_ids
            {
                // No change
                continue;
            }

            diff.subscribed_topics.push(SubscribedTopic {
                name: name.clone(),
                subscriber_ids: subscriber_ids.iter().cloned().collect(),
            });
        }

        // Topics that lost all subscribers but still have publishers are not removed, so send an
        // empty subscriber list to clear the previous subscribers.
        for name in self.subscribed_topics.keys() {
            if !other.subscribed_topics.contains_key(name)
                && other.published_topics.contains_key(name)
            {
                diff.subscribed_topics.push(SubscribedTopic {
                    name: name.clone(),
                    subscriber_ids: vec![],
                });
            }
        }

        // Get new or changed advertised services
        for (name, provider_ids) in &other.advertised_services {
            if let Some(self_provider_ids) = self.advertised_services.get(name)
                && self_provider_ids == provider_ids
            {
                // No change
                continue;
            }

            diff.advertised_services.push(AdvertisedService {
                name: name.clone(),
                provider_ids: provider_ids.iter().cloned().collect(),
            });
        }

        // Get removed advertised services
        diff.removed_services = self
            .advertised_services
            .keys()
            .filter(|name| !other.advertised_services.contains_key(*name))
            .cloned()
            .collect();

        // Get the topics from both published_topics and subscribed_topics that are no longer in
        // either. There may be duplicates, so collect into a hashset first.
        let removed_topics: HashSet<_> = self
            .published_topics
            .keys()
            .chain(self.subscribed_topics.keys())
            .filter(|name| {
                !other.published_topics.contains_key(*name)
                    && !other.subscribed_topics.contains_key(*name)
            })
            .collect();
        diff.removed_topics = removed_topics.into_iter().cloned().collect();

        diff
    }

    /// Returns a `ConnectionGraphUpdate` message for the initial state of the graph.
    pub(crate) fn as_initial_update(&self) -> ConnectionGraphUpdate {
        ConnectionGraph::default().diff(self)
    }

    /// Replaces the connection graph content.
    ///
    /// The set of subscribers is not modified.
    ///
    /// Returns a `ConnectionGraphUpdate` message describing the delta update.
    pub(crate) fn update(&mut self, new: ConnectionGraph) -> ConnectionGraphUpdate {
        let diff = self.diff(&new);
        self.published_topics = new.published_topics;
        self.subscribed_topics = new.subscribed_topics;
        self.advertised_services = new.advertised_services;
        diff
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_empty_update() {
        let mut graph = ConnectionGraph::new();
        let updated = ConnectionGraph::new();
        let diff = graph.update(updated);
        assert_eq!(diff, ConnectionGraphUpdate::default());
    }

    #[test]
    fn test_new_published_topic() {
        let mut graph = ConnectionGraph::new();
        let mut updated = ConnectionGraph::new();

        updated.published_topics.insert(
            "topic1".to_string(),
            HashSet::from(["publisher1".to_string()]),
        );

        let diff = graph.update(updated);

        assert_eq!(
            diff,
            ConnectionGraphUpdate {
                published_topics: vec![PublishedTopic::new("topic1", ["publisher1"])],
                ..Default::default()
            },
        );
    }

    #[test]
    fn test_removed_topic() {
        let mut graph = ConnectionGraph::new();
        graph.published_topics.insert(
            "topic1".to_string(),
            HashSet::from(["publisher1".to_string()]),
        );

        let updated = ConnectionGraph::new();
        let diff = graph.update(updated);

        assert_eq!(
            diff,
            ConnectionGraphUpdate {
                removed_topics: vec!["topic1".into()],
                ..Default::default()
            }
        );
    }

    #[test]
    fn test_changed_publishers() {
        let mut graph = ConnectionGraph::new();
        graph.published_topics.insert(
            "topic1".to_string(),
            HashSet::from(["publisher1".to_string()]),
        );

        let mut updated = ConnectionGraph::new();
        updated.published_topics.insert(
            "topic1".to_string(),
            HashSet::from(["publisher2".to_string()]),
        );

        let diff = graph.update(updated);

        assert_eq!(
            diff,
            ConnectionGraphUpdate {
                published_topics: vec![PublishedTopic::new("topic1", ["publisher2"])],
                ..Default::default()
            }
        );
    }

    #[test]
    fn test_service_changes() {
        let mut graph = ConnectionGraph::new();
        graph.advertised_services.insert(
            "service1".to_string(),
            HashSet::from(["provider1".to_string()]),
        );

        let mut updated = ConnectionGraph::new();
        updated.advertised_services.insert(
            "service2".to_string(),
            HashSet::from(["provider2".to_string()]),
        );

        let diff = graph.update(updated);

        assert_eq!(
            diff,
            ConnectionGraphUpdate {
                advertised_services: vec![AdvertisedService::new("service2", ["provider2"])],
                removed_services: vec!["service1".into()],
                ..Default::default()
            }
        );
    }

    #[test]
    fn test_complex_update() {
        let mut graph = ConnectionGraph::new();
        graph.published_topics.insert(
            "topic1".to_string(),
            HashSet::from(["publisher1".to_string()]),
        );
        graph.subscribed_topics.insert(
            "topic1".to_string(),
            HashSet::from(["subscriber1".to_string()]),
        );
        graph.advertised_services.insert(
            "service1".to_string(),
            HashSet::from(["provider1".to_string()]),
        );

        let mut updated = ConnectionGraph::new();
        updated.published_topics.insert(
            "topic2".to_string(),
            HashSet::from(["publisher2".to_string()]),
        );
        updated.subscribed_topics.insert(
            "topic2".to_string(),
            HashSet::from(["subscriber2".to_string()]),
        );
        updated.advertised_services.insert(
            "service2".to_string(),
            HashSet::from(["provider2".to_string()]),
        );

        let diff = graph.update(updated);

        assert_eq!(
            diff,
            ConnectionGraphUpdate {
                published_topics: vec![PublishedTopic::new("topic2", ["publisher2"])],
                subscribed_topics: vec![SubscribedTopic::new("topic2", ["subscriber2"])],
                advertised_services: vec![AdvertisedService::new("service2", ["provider2"])],
                removed_topics: vec!["topic1".into()],
                removed_services: vec!["service1".into()],
            }
        );
    }

    #[test]
    fn test_topic_loses_publishers_keeps_subscribers() {
        let mut graph = ConnectionGraph::new();
        graph.published_topics.insert(
            "topic1".to_string(),
            HashSet::from(["publisher1".to_string()]),
        );
        graph.subscribed_topics.insert(
            "topic1".to_string(),
            HashSet::from(["subscriber1".to_string()]),
        );

        let mut updated = ConnectionGraph::new();
        updated.subscribed_topics.insert(
            "topic1".to_string(),
            HashSet::from(["subscriber1".to_string()]),
        );

        let diff = graph.update(updated);

        assert_eq!(
            diff,
            ConnectionGraphUpdate {
                published_topics: vec![PublishedTopic::new("topic1", Vec::<String>::new())],
                ..Default::default()
            }
        );
    }

    #[test]
    fn test_topic_loses_subscribers_keeps_publishers() {
        let mut graph = ConnectionGraph::new();
        graph.published_topics.insert(
            "topic1".to_string(),
            HashSet::from(["publisher1".to_string()]),
        );
        graph.subscribed_topics.insert(
            "topic1".to_string(),
            HashSet::from(["subscriber1".to_string()]),
        );

        let mut updated = ConnectionGraph::new();
        updated.published_topics.insert(
            "topic1".to_string(),
            HashSet::from(["publisher1".to_string()]),
        );

        let diff = graph.update(updated);

        assert_eq!(
            diff,
            ConnectionGraphUpdate {
                subscribed_topics: vec![SubscribedTopic::new("topic1", Vec::<String>::new())],
                ..Default::default()
            }
        );
    }
}
