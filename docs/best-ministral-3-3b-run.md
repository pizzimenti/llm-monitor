# Best Ministral 3 3B Run

Kept run:
- [best-ministral-3-3b-8-ball](/home/bradley/Code/llm-monitor/logs/sessions/best-ministral-3-3b-8-ball)

Why this run was kept:
- It produced the best 8-ball reasoning result from the server-side prompt experiments.
- It also showed strong utilization during the request window.

Settings:
- model: `mistralai/ministral-3-3b`
- endpoint: `http://127.0.0.1:1234/v1/chat/completions`
- temperature: `0.1`

Prompt files:
- user prompt: [8-ball-brief.txt](/home/bradley/Code/llm-monitor/prompts/8-ball-brief.txt)
- system prompt: [8-ball-branch-check-system.txt](/home/bradley/Code/llm-monitor/prompts/8-ball-branch-check-system.txt)

Preserved artifacts:
- [request.json](/home/bradley/Code/llm-monitor/logs/sessions/best-ministral-3-3b-8-ball/request.json)
- [response.json](/home/bradley/Code/llm-monitor/logs/sessions/best-ministral-3-3b-8-ball/response.json)
- [run_info.txt](/home/bradley/Code/llm-monitor/logs/sessions/best-ministral-3-3b-8-ball/run_info.txt)
- [metrics_window.csv](/home/bradley/Code/llm-monitor/logs/sessions/best-ministral-3-3b-8-ball/metrics_window.csv)
- [hardware_summary.txt](/home/bradley/Code/llm-monitor/logs/sessions/best-ministral-3-3b-8-ball/hardware_summary.txt)

Hardware summary for the preserved run:
- samples: `12`
- average CPU utilization: `19.14%`
- average GPU busy: `69.00%`

Why the answer quality stood out:
- It correctly handled the critical three-ball branch by stating that if the second weighing balances, the unweighed third ball is heavy.
- Shorter and more disciplined than the looser prompt variants.
