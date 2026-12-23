#!/usr/bin/env ruby
# frozen_string_literal: true
# HGIS 开发计划工具：校验 / 统计 / 取下一个任务 / 生成进度看板
# 用法：
#   ruby plan/tools/plan.rb validate
#   ruby plan/tools/plan.rb next
#   ruby plan/tools/plan.rb stats
#   ruby plan/tools/plan.rb board        # 重写 plan/progress.md

require 'yaml'
require 'time'

ROOT = File.expand_path('../..', __dir__)
BACKLOG = File.join(ROOT, 'plan', 'backlog.yaml')
BOARD = File.join(ROOT, 'plan', 'progress.md')
STATUSES = %w[todo in_progress blocked review done].freeze

def load_plan
  data = YAML.load_file(BACKLOG)
  tasks = data['epics'].flat_map do |e|
    e['tasks'].map { |t| t.merge('epic' => e['id'], 'phase' => e['phase'], 'status' => (t['status'] || 'todo')) }
  end
  [data, tasks]
end

def done?(t)
  t['status'] == 'done'
end

def ready?(t, by_id)
  t['status'] == 'todo' && !t['refine'] && (t['deps'] || []).all? { |d| by_id[d] && done?(by_id[d]) }
end

def phase_index(data)
  data['phases'].each_with_index.to_h { |p, i| [p['id'], i] }
end

def cmd_validate(data, tasks)
  errors = []
  ids = tasks.map { |t| t['id'] }
  errors << "重复 ID: #{ids.group_by { |x| x }.select { |_, v| v.size > 1 }.keys.join(', ')}" if ids.uniq.size != ids.size
  by_id = tasks.to_h { |t| [t['id'], t] }
  pi = phase_index(data)
  tasks.each do |t|
    errors << "#{t['id']} 缺少 title" if t['title'].to_s.empty?
    errors << "#{t['id']} 缺少 size" unless %w[S M L].include?(t['size'])
    errors << "#{t['id']} 状态非法: #{t['status']}" unless STATUSES.include?(t['status'])
    (t['deps'] || []).each do |d|
      errors << "#{t['id']} 依赖不存在: #{d}" unless by_id[d]
      errors << "#{t['id']} 自依赖" if d == t['id']
      next unless by_id[d]
      if pi[by_id[d]['phase']] > pi[t['phase']]
        errors << "#{t['id']}(#{t['phase']}) 依赖了更晚阶段的任务 #{d}(#{by_id[d]['phase']})"
      end
    end
  end
  # 环检测
  state = {}
  visit = lambda do |id, stack|
    return if state[id] == :done
    errors << "循环依赖: #{stack.join(' -> ')} -> #{id}" if state[id] == :visiting
    return if state[id] == :visiting
    state[id] = :visiting
    (by_id[id]['deps'] || []).each { |d| visit.call(d, stack + [id]) if by_id[d] }
    state[id] = :done
  end
  ids.each { |id| visit.call(id, []) }
  if errors.empty?
    puts "OK: #{tasks.size} tasks, #{data['epics'].size} epics, #{data['phases'].size} phases"
    true
  else
    puts "FAIL: #{errors.size} problem(s)"
    errors.each { |e| puts "  - #{e}" }
    false
  end
end

def cmd_stats(data, tasks)
  by_id = tasks.to_h { |t| [t['id'], t] }
  puts format('%-4s %-8s %5s %5s %5s %5s %5s %5s', 'phase', 'name', 'total', 'todo', 'doing', 'block', 'review', 'done')
  data['phases'].each do |p|
    ts = tasks.select { |t| t['phase'] == p['id'] }
    c = STATUSES.to_h { |s| [s, ts.count { |t| t['status'] == s }] }
    puts format('%-4s %-8s %5d %5d %5d %5d %5d %5d', p['id'], p['name'][0, 6], ts.size,
                c['todo'], c['in_progress'], c['blocked'], c['review'], c['done'])
  end
  total_done = tasks.count { |t| done?(t) }
  ready = tasks.select { |t| ready?(t, by_id) }
  puts "\n合计 #{tasks.size} 个任务，已完成 #{total_done}（#{(total_done * 100.0 / tasks.size).round(1)}%），可执行 #{ready.size}"
  puts "剩余估算：#{ready.first ? ready.first['id'] : '-'} 起；当前阶段 #{data['phases'].find { |p| p['id'] == (ready.first && ready.first['phase']) }&.dig('id') || '全部完成'}"
end

def cmd_next(data, tasks)
  by_id = tasks.to_h { |t| [t['id'], t] }
  t = tasks.find { |x| ready?(x, by_id) }
  unless t
    puts 'NO_READY_TASK'
    return
  end
  puts "ID: #{t['id']}"
  puts "阶段: #{t['phase']} / Epic: #{t['epic']} / 大小: #{t['size']}"
  puts "标题: #{t['title']}"
  puts "依赖: #{(t['deps'] || []).empty? ? '无' : t['deps'].join(', ')}"
  puts "交付: #{t['deliverable']}"
  puts "验收: #{t['acceptance']}"
  puts "验证: #{t['verify']}"
end

def cmd_board(data, tasks)
  by_id = tasks.to_h { |t| [t['id'], t] }
  total = tasks.size
  done = tasks.count { |t| done?(t) }
  ready = tasks.select { |t| ready?(t, by_id) }
  blocked = tasks.select { |t| t['status'] == 'blocked' }
  review = tasks.select { |t| t['status'] == 'review' }
  doing = tasks.select { |t| t['status'] == 'in_progress' }

  out = +"# HGIS 进度看板\n\n"
  out << "> 本文件由 `ruby plan/tools/plan.rb board` 从 `plan/backlog.yaml` 生成，请勿手工编辑。\n"
  out << "> 最近生成：#{Time.now.strftime('%Y-%m-%d %H:%M')}（Asia/Shanghai）\n\n"
  out << "## 总进度\n\n"
  out << "| 指标 | 数值 |\n| --- | --- |\n"
  out << "| 任务总数 | #{total} |\n| 已完成 | #{done}（#{(done * 100.0 / total).round(1)}%） |\n"
  out << "| 进行中 | #{doing.size} |\n| 待验收 | #{review.size} |\n| 阻塞 | #{blocked.size} |\n| 当前可执行 | #{ready.size} |\n\n"

  out << "## 分阶段进度\n\n| 阶段 | 名称 | 总数 | 完成 | 进行中 | 阻塞 | 待验收 | 完成率 |\n| --- | --- | --- | --- | --- | --- | --- | --- |\n"
  data['phases'].each do |p|
    ts = tasks.select { |t| t['phase'] == p['id'] }
    c = ->(s) { ts.count { |t| t['status'] == s } }
    rate = ts.empty? ? 0 : (c.call('done') * 100.0 / ts.size).round(1)
    out << "| #{p['id']} | #{p['name']} | #{ts.size} | #{c.call('done')} | #{c.call('in_progress')} | #{c.call('blocked')} | #{c.call('review')} | #{rate}% |\n"
  end

  out << "\n## 当前可执行（前 12 个）\n\n"
  if ready.empty?
    out << "_暂无。请检查 blocked / review，或细化下一个 refine 任务。_\n"
  else
    out << "| ID | 阶段 | 任务 | 大小 | 验证 |\n| --- | --- | --- | --- | --- |\n"
    ready.first(12).each do |t|
      out << "| #{t['id']} | #{t['phase']} | #{t['title']} | #{t['size']} | `#{t['verify']}` |\n"
    end
  end

  unless doing.empty?
    out << "\n## 进行中\n\n"
    doing.each { |t| out << "- #{t['id']} #{t['title']}（#{t['epic']}）\n" }
  end
  unless review.empty?
    out << "\n## 待验收\n\n"
    review.each { |t| out << "- #{t['id']} #{t['title']}\n" }
  end
  unless blocked.empty?
    out << "\n## 阻塞\n\n"
    blocked.each { |t| out << "- #{t['id']} #{t['title']}：#{t['note'] || '未填写原因'}\n" }
  end

  done_tasks = tasks.select { |t| done?(t) }
  unless done_tasks.empty?
    out << "\n## 最近完成\n\n"
    done_tasks.last(20).reverse_each { |t| out << "- #{t['id']} #{t['title']}（#{t['done_at'] || '-'}）\n" }
  end

  out << "\n## 阶段 Epic 概览\n\n"
  data['epics'].each do |e|
    ts = e['tasks'].map { |t| by_id[t['id']] }
    d = ts.count { |t| done?(t) }
    flag = e['refine'] || ts.all? { |t| t['refine'] } ? '（待细化）' : ''
    out << "- **#{e['id']} #{e['name']}**#{flag}：#{d}/#{ts.size}\n"
  end

  File.write(BOARD, out)
  puts "wrote #{BOARD} (#{total} tasks, #{done} done, #{ready.size} ready)"
end

data, tasks = load_plan
case ARGV[0]
when 'validate' then exit(cmd_validate(data, tasks) ? 0 : 1)
when 'stats' then cmd_stats(data, tasks)
when 'next' then cmd_next(data, tasks)
when 'board' then cmd_board(data, tasks)
else
  puts 'usage: plan.rb [validate|next|stats|board]'
  exit 1
end
