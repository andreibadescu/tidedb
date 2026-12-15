## MODIFIED Requirements

### Requirement: Planned leave
An operator SHALL be able to remove a node from the cluster on purpose. The leaving node SHALL first hand its data to the nodes that take over its key ranges. It SHALL then be marked `left` and its ring positions removed. A `left` node SHALL NOT be re-added by stale gossip. A decommission SHALL run to the end even if the client that requested it disconnects, and a decommission request that arrives while one is running SHALL wait for and return that one's result.

#### Scenario: Decommission a node
- **WHEN** an operator decommissions node D in a four-node cluster with replication factor 3
- **THEN** D's data is copied to the new owners, D is marked `left` on all nodes, and every key stays readable at `quorum`

#### Scenario: Client disconnects during a decommission
- **WHEN** the client that requested a decommission disconnects while the node is handing its data over
- **THEN** the node still finishes: it becomes `left` on every node and its keys stay readable at `all`

#### Scenario: Repeated decommission request
- **WHEN** a second decommission request reaches a node while its decommission is running
- **THEN** the second request waits and returns the same completed result as the first
