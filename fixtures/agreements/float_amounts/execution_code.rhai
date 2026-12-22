/// Subject: A broken example. It adds amounts as floats.

let total = 0.0;
for a in consumed_inputs.spender_allocations {
  total += a.data.amount["0"].to_num();
}

return #{
  "output": #{
    "unyt_allocation": [#{
      "receiver": inputs.receiver.data,
      "amounts": #{ "0": total.to_string() },
      "sources": []
    }]
  }
}
