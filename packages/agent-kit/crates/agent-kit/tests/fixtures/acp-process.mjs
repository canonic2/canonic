import { createInterface } from "node:readline"

const send = body => console.log(JSON.stringify({jsonrpc:"2.0", ...body}))
let prompt
for await (const line of createInterface({input:process.stdin})) {
  const {id, method, params, result} = JSON.parse(line)
  switch (method) {
    case "initialize":
      send({id, result:{protocolVersion:1, agentInfo:{name:"acme",version:"agy_acp_server_1.5.30"}, agentCapabilities:{loadSession:true,sessionCapabilities:{close:{}},_meta:{fx:{steering:true}}}, argv:process.argv.slice(2)}})
      break
    case "session/load": {
      const current = params.sessionId
      const update = sessionId => send({method:"session/update", params:{sessionId,update:{
        sessionUpdate:"agent_message_chunk",content:{type:"text",text:"history"}
      }}})
      update(current)
      if (current === "silent") break
      if (current === "unrelated") update("different")
      else if (current === "noise") send({method:"$/progress",params:{sessionId:current}})
      else update(current)
      send({id,result:null})
      break
    }
    case "session/new":
      send({id,result:{sessionId:"one"}})
      break
    case "session/prompt":
      if (params._meta?.fx?.steer === true) {
        if (!prompt || prompt === id || params.sessionId !== "one" || params.prompt[0].text !== "fx follow") throw Error()
        send({id, result:{stopReason:"end_turn",_meta:{fx:{steering:"absorbed"}}}})
        break
      }
      if (params.sessionId === "large") {
        send({id, result:{stopReason:"end_turn", size:params.prompt[0].text.length}})
        break
      }
      if (params.prompt[0].text === "live follow-up") {
        if (!prompt || prompt === id || params.sessionId !== "one") throw Error()
        send({id,result:{stopReason:"end_turn"}})
        break
      }
      prompt = id
      send({method:"session/update", params:{sessionId:"one",update:{sessionUpdate:"agent_message_chunk",content:params.prompt[0]}}})
      send({id:"approval",method:"session/request_permission",params:{
        sessionId:"one",toolCall:{toolCallId:"review",kind:"execute",title:"Review"},
        options:[{optionId:"once",kind:"allow_once",name:"Once"}]
      }})
      if (params.prompt[0].text === "withdraw") {
        send({method:"$/cancel_request",params:{requestId:"approval"}})
        send({id:prompt,result:{stopReason:"cancelled"}})
      }
      break
    case "_session/steer":
      if (!prompt || params.message !== "follow" || params.sessionId !== "one") throw Error()
      send({id, result:{queued:true, messageId:"m5"}})
      send({method:"session/update", params:{sessionId:"one", update:{
        sessionUpdate:"session_info_update",_meta:{kiro:{kind:"steering_injected",messageId:"m5"}}
      }}})
      break
    case "session/cancel":
      send({id:prompt,result:{stopReason:"cancelled"}})
      break
    case "session/close":
      send({id,result:{}})
      break
    default:
      if (id !== "approval" || result.outcome.outcome !== "cancelled") throw Error()
      send({id:prompt,result:{stopReason:"end_turn"}})
  }
}
