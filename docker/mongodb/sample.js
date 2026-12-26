// A shop to browse and to measure on: 50,000 customers and 1,000,000 orders that point to them. The
// server makes the documents itself, the same ones every time, in about 15 seconds. Run by hand:
//   docker compose -f docker/compose.yml exec mongodb mongosh --quiet --host localhost --tls \
//     --tlsCAFile /run/qd-mongodb/ca.pem -u qd -p qd_test --authenticationDatabase admin /qd/sample.js
const shop = db.getSiblingDB("shop");
const digits = (n, width) => ({
  $substrBytes: [{ $toString: { $add: [{ $toLong: 10 ** width }, n] } }, 1, width],
});
const id = (kind, n) => ({ $toObjectId: { $concat: [kind, digits(n, 12)] } });
const pick = (values, n) => ({ $arrayElemAt: [values, { $mod: [n, values.length] }] });
const money = (n) => ({ $divide: [{ $toDecimal: n }, NumberDecimal("100")] });
const numbered = (thousands) => [
  { $documents: [{ thousand: { $range: [0, thousands] } }] },
  { $unwind: "$thousand" },
  { $set: { n: { $range: [0, 1000] } } },
  { $unwind: "$n" },
  { $set: { n: { $add: [{ $multiply: ["$thousand", 1000] }, "$n"] } } },
];
const cities = ["Hanoi", "Da Nang", "Hue", "Can Tho", "Lyon", "Osaka", "Porto", "Turin"];
const countries = ["VN", "VN", "VN", "VN", "FR", "JP", "PT", "IT"];

shop.aggregate([
  ...numbered(50),
  {
    $project: {
      _id: id("650000000000", "$n"),
      name: { $concat: [pick(["An", "Binh", "Chi", "Dung", "Emma", "Yuki"], "$n"), " ", digits("$n", 5)] },
      email: { $concat: ["customer", { $toString: "$n" }, "@example.com"] },
      since: { $add: [ISODate("2020-01-01T00:00:00Z"), { $multiply: ["$n", 3600000] }] },
    },
  },
  { $out: "customers" },
]);

shop.aggregate([
  ...numbered(1000),
  { $set: { r: { $mod: [{ $multiply: ["$n", 7919] }, 1000003] } } },
  {
    $project: {
      _id: id("660000000000", "$n"),
      number: { $toInt: "$n" },
      customer_id: id("650000000000", { $mod: ["$r", 50000] }),
      status: pick(["paid", "paid", "paid", "sent", "sent", "returned", "open"], "$r"),
      total: money({ $add: [500, "$r"] }),
      placed_at: { $add: [ISODate("2024-01-01T00:00:00Z"), { $multiply: ["$n", 60000] }] },
      address: {
        city: pick(cities, "$r"),
        country: pick(countries, "$r"),
        geo: { lat: { $divide: [{ $mod: ["$r", 90000] }, 1000] }, lng: { $divide: [{ $mod: ["$r", 180000] }, 1000] } },
      },
      items: {
        $map: {
          input: { $range: [0, { $add: [1, { $mod: ["$r", 4] }] }] },
          as: "i",
          in: {
            sku: { $concat: ["SKU-", digits({ $mod: [{ $add: ["$r", "$$i"] }, 9000] }, 4)] },
            quantity: { $toInt: { $add: [1, { $mod: [{ $add: ["$r", "$$i"] }, 5] }] } },
            price: money({ $add: [100, { $mod: [{ $multiply: ["$r", { $add: ["$$i", 1] }] }, 90000] }] }),
          },
        },
      },
      coupon: { $switch: { branches: [
        { case: { $eq: [{ $mod: ["$n", 10] }, 0] }, then: "WELCOME" },
        { case: { $eq: [{ $mod: ["$n", 10] }, 1] }, then: null },
      ], default: "$$REMOVE" } },
    },
  },
  { $out: "orders" },
]);
shop.orders.createIndex({ customer_id: 1 });
shop.orders.createIndex({ placed_at: 1 });
shop.getCollection("paid_orders").drop();
shop.createView("paid_orders", "orders", [{ $match: { status: "paid" } }]);
print(shop.customers.countDocuments(), "customers,", shop.orders.countDocuments(), "orders");
