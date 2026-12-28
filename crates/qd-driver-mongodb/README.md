# qd-driver-mongodb

querydo's driver for MongoDB 4.4 and later. A session only reads: the commands it can send are a closed list (`src/command.rs`), and so are the pipeline stages (`src/stages.rs`). Writes go through a writer with a connection and a closed list of its own (`src/write.rs`), and a read-only connection gets none.

## Credit

The driver speaks MongoDB's protocol itself. How it does follows the official Rust driver, [`mongodb`](https://github.com/mongodb/mongo-rust-driver) 3.11, under the Apache License 2.0: the message format, the login conversations, the rules for what DNS may say of a `mongodb+srv` address, and which answers mean that another server is the primary now.

Documents are read and written with the crate [`bson`](https://github.com/mongodb/bson-rust), under the MIT license.
