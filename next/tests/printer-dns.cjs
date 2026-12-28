'use strict'
const assert = require('node:assert/strict')
const dgram = require('node:dgram')

// Answer A questions on a disposable, loopback-only test resolver.
module.exports = function printerDns(records, respond = (_, send) => send()) {
  const dns = dgram.createSocket('udp4')
  dns.on('message', (query, peer) => {
    const name = query.toString('ascii', 13, 13 + query[12]).toLowerCase()
    // Echo the original question, including any mixed-case resolver challenge.
    const end = 12 + 1 + query[12] + 1 + 4
    assert.equal(query.readUInt16BE(end - 4), 1)
    const reply = Buffer.from(query.subarray(0, end))
    const addresses = records(name)
    reply.writeUInt16BE(addresses.length ? 0x8180 : 0x8183, 2)
    reply.writeUInt16BE(addresses.length, 6)
    reply.writeUInt32BE(0, 8)
    const answers = addresses.map((ip) => Buffer.from([0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 30, 0, 4, ...ip]))
    const send = () => dns.send(Buffer.concat([reply, ...answers]), peer.port, peer.address)
    respond(name, send)
  })
  dns.bind(0, '127.0.0.1')
  return dns
}
