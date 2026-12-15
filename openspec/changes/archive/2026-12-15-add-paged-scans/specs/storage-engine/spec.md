## ADDED Requirements

### Requirement: Paged range iteration
The storage engine SHALL return one page of a token interval: the newest version of each key
(tombstones included) whose token is in the interval and that comes after a given
`(token, key)` position, in `(token, key)` order, up to a record count and a byte count, and
whether more records follow. It SHALL read the memtables and each SSTable only from that
position, without loading the rest of the interval.

#### Scenario: Pages cover a range
- **WHEN** keys with several versions are spread over the memtable and several SSTables and a hash range is read page by page with small limits
- **THEN** the pages together equal the full iteration of that range, with no key twice and each with its newest version
