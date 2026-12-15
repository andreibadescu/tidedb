## ADDED Requirements

### Requirement: Pages always make progress
A storage engine page SHALL hold at least one record when the interval has one after the start position, whatever the record and byte limits: a limit of 0 counts as 1.

#### Scenario: Zero limits still make progress
- **WHEN** a page is read with a record limit of 0 and a byte limit of 0 from an interval whose first key has a newer version in the memtable than in an SSTable
- **THEN** the page holds exactly that key with its newest version, and more records follow
