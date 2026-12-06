# An account's home moves by converting the row in place

## Context

A member of a host's node who sets up a node of their own had a new, separate identity there; the
host's account could not follow them (`docs/people-and-nodes.md`, "Graduation to a node").

## Decision

- The account row on the host is converted into a vouched account whose home is the person's node
  (`home_node`, `home_user`), keeping its id. Memberships, project-admin roles, claims and tokens
  all hang off that id, so nothing is re-keyed or copied. No schema change.
- Proof is the existing sign-in handshake with the roles reversed and `purpose = move-home` signed
  into both messages. The person must also re-enter their credential on the host first.
- Refused for node admins (a vouched account cannot be admin except on a `same` pairing) and for
  accounts that are already vouched. An existing vouched row for the same home account is merged in.
- API tokens made before the move keep working. Without this the person's laptop clients break at
  the moment of the move, and a vouched account cannot mint new ones (no password). Unpairing the new
  home, or turning its sign-in off, ends them.
- Project data does not move with the account; the host offers the person's projects to the new node
  through the ordinary project-admin allow, and the new node pulls.

## Consequences

Moving back (the new home's account to the old node again) needs the same flow in the other direction
and is not built. Tokens are a deliberate exception to "a vouched account lasts a day".
