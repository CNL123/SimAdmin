import { useCallback, useEffect, useState } from 'react'
import {
  Alert,
  Avatar,
  Box,
  Button,
  Card,
  CardContent,
  Chip,
  CircularProgress,
  Dialog,
  DialogActions,
  DialogContent,
  DialogTitle,
  Fade,
  IconButton,
  List,
  ListItem,
  ListItemAvatar,
  ListItemSecondaryAction,
  ListItemText,
  Paper,
  Snackbar,
  Tab,
  Tabs,
  TextField,
  Tooltip,
  Typography,
} from '@mui/material'
import {
  Backspace,
  AddCircleOutline,
  Call,
  CallEnd,
  CallMade,
  CallReceived,
  Delete,
  DeleteSweep,
  Dialpad,
  History,
  Phone as PhoneIcon,
  PhoneCallback,
  PhoneMissed,
  Refresh,
} from '@mui/icons-material'
import { type CallInfo, type CallRecord, type CallStats } from '../api/current'
import { useSimAdminApi } from '../contexts/ApiContext'
import { useCallsRealtime } from '../hooks/useCallsRealtime'

const dialpadButtons = [
  ['1', '2', '3'],
  ['4', '5', '6'],
  ['7', '8', '9'],
  ['*', '0', '#'],
]

const emptyStats: CallStats = {
  total: 0,
  incoming: 0,
  outgoing: 0,
  missed: 0,
  total_duration: 0,
}

function getStateLabel(state: string): string {
  const labels: Record<string, string> = {
    active: '通话中',
    dialing: '拨号中',
    alerting: '响铃中',
    incoming: '来电',
    waiting: '等待接听',
    held: '保持',
    terminated: '已结束',
  }
  return labels[state] || state
}

function directionLabel(direction: string): string {
  if (direction === 'incoming') return '来电'
  if (direction === 'outgoing') return '拨出'
  if (direction === 'missed') return '未接'
  return '未知'
}

function formatDuration(seconds: number): string {
  const mins = Math.floor(seconds / 60)
  const secs = seconds % 60
  return `${mins}:${secs.toString().padStart(2, '0')}`
}

function formatTime(timestamp: string): string {
  const date = new Date(timestamp)
  if (Number.isNaN(date.getTime())) return timestamp
  const now = new Date()
  if (date.toDateString() === now.toDateString()) {
    return date.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' })
  }
  return date.toLocaleDateString('zh-CN', {
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
  })
}

function getCallIcon(direction: string, answered: boolean) {
  if (direction === 'missed') return <PhoneMissed color="error" />
  if (direction === 'incoming') return answered ? <CallReceived color="success" /> : <PhoneMissed color="error" />
  return <CallMade color="primary" />
}

export default function PhonePage() {
  const api = useSimAdminApi()
  const [tabValue, setTabValue] = useState(0)
  const { calls, connection, refresh: refreshCalls } = useCallsRealtime(api)
  const [dialNumber, setDialNumber] = useState('')
  const [dialLoading, setDialLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [success, setSuccess] = useState<string | null>(null)
  const [callHistory, setCallHistory] = useState<CallRecord[]>([])
  const [callStats, setCallStats] = useState<CallStats>(emptyStats)
  const [historyLoading, setHistoryLoading] = useState(false)
  const [clearDialogOpen, setClearDialogOpen] = useState(false)

  const fetchCallHistory = useCallback(async () => {
    setHistoryLoading(true)
    try {
      const response = await api.getCallHistory({ limit: 100, offset: 0 })
      setCallHistory(response.data?.records ?? [])
      setCallStats(response.data?.stats ?? emptyStats)
    } catch (err) {
      console.warn('获取通话记录失败:', err)
    } finally {
      setHistoryLoading(false)
    }
  }, [api])

  // 通话状态由 SSE 推送；这里只在挂载时拉一次通话记录。
  useEffect(() => {
    void fetchCallHistory()
  }, [fetchCallHistory])

  const handleDialpadPress = (digit: string) => {
    setDialNumber((prev) => prev + digit)
  }

  const handleDial = async (number = dialNumber) => {
    const target = number.trim()
    if (!target) {
      setError('请输入电话号码')
      return
    }

    setDialLoading(true)
    setError(null)
    setSuccess(null)
    try {
      const response = await api.dialCall(target)
      const path = response.data?.path
      // 通话状态由后端 SSE 推送，这里只做一次兜底刷新，
      // 避免推送尚未到达时界面短暂空白。
      if (path) void refreshCalls()
      setSuccess(`正在拨打 ${target}`)
      setDialNumber('')
      void fetchCallHistory()
    } catch (err) {
      setError(err instanceof Error ? err.message : '拨号失败')
    } finally {
      setDialLoading(false)
    }
  }

  const handleHangupAll = async () => {
    setError(null)
    setSuccess(null)
    const currentCalls = calls
    try {
      if (currentCalls.length === 1) {
        await api.hangupCall(currentCalls[0].path)
      } else {
        await api.hangupAllCalls()
      }
      setSuccess('已挂断所有通话')
      void refreshCalls()
      void fetchCallHistory()
    } catch (err) {
      setError(err instanceof Error ? err.message : '挂断失败')
    }
  }

  const handleAnswer = async (call: CallInfo) => {
    setError(null)
    setSuccess(null)
    try {
      await api.answerCall(call.path)
      setSuccess(`已接听 ${call.phone_number || '来电'}`)
      void refreshCalls()
    } catch (err) {
      setError(err instanceof Error ? err.message : '接听失败')
    }
  }

  // 通话中按键（语音菜单 / 查话费）。
  // 只降级提示，不打断通话：DTMF 失败通常只是 modem 不支持。
  const handleDtmf = async (digit: string) => {
    if (!singleCall) return
    try {
      await api.sendDtmf(singleCall.path, digit)
    } catch (err) {
      setError(err instanceof Error ? err.message : '按键发送失败')
    }
  }
  const handleDeleteRecord = async (id: number) => {
    setError(null)
    try {
      await api.deleteCallRecord(id)
      setSuccess('记录已删除')
      void fetchCallHistory()
    } catch (err) {
      setError(err instanceof Error ? err.message : '删除记录失败')
    }
  }

  const handleClearHistory = async () => {
    setClearDialogOpen(false)
    setError(null)
    try {
      await api.clearCallHistory()
      setSuccess('所有通话记录已清空')
      void fetchCallHistory()
    } catch (err) {
      setError(err instanceof Error ? err.message : '清空记录失败')
    }
  }

  const handleFillFromHistory = (phoneNumber: string) => {
    setDialNumber(phoneNumber)
    setTabValue(0)
  }

  const singleCall = calls.length === 1 ? calls[0] : null

  return (
    <Box>
      <Box display="flex" alignItems="center" gap={1} mb={2}>
        <Typography variant="h5" fontWeight={700}>电话管理</Typography>
        {connection === 'live' ? (
          <Chip
            label="实时"
            size="small"
            color="success"
            variant="outlined"
            title="通话状态由服务端主动推送，无需轮询"
          />
        ) : (
          <Chip
            label={connection === 'degraded' ? '降级轮询' : '连接中'}
            size="small"
            color={connection === 'degraded' ? 'warning' : 'default'}
            variant="outlined"
            title={
              connection === 'degraded'
                ? '实时推送不可用，已退回 30 秒低频轮询'
                : '正在建立实时推送连接'
            }
          />
        )}
      </Box>

      <Snackbar open={!!error} autoHideDuration={4000} resumeHideDuration={3000} onClose={() => setError(null)} anchorOrigin={{ vertical: 'top', horizontal: 'center' }}>
        <Alert severity="error" onClose={() => setError(null)} variant="filled">{error}</Alert>
      </Snackbar>
      <Snackbar open={!!success} autoHideDuration={3000} resumeHideDuration={3000} onClose={() => setSuccess(null)} anchorOrigin={{ vertical: 'top', horizontal: 'center' }}>
        <Alert severity="success" onClose={() => setSuccess(null)} variant="filled">{success}</Alert>
      </Snackbar>

      <Fade in={calls.length > 0}>
        <Paper
          elevation={6}
          sx={{
            mb: 2,
            p: 2,
            bgcolor: 'success.main',
            color: 'white',
            display: calls.length > 0 ? 'block' : 'none',
          }}
        >
          <Box display="flex" justifyContent="space-between" alignItems="center" gap={2}>
            <Box display="flex" alignItems="center" gap={2}>
              <PhoneCallback />
              <Box>
                <Typography variant="h6" fontWeight={600}>
                  {singleCall ? (singleCall.phone_number || '未知号码') : `${calls.length} 个通话中`}
                </Typography>
                {singleCall && (
                  <Typography variant="body2" sx={{ opacity: 0.9 }}>
                    {getStateLabel(singleCall.state)} - {directionLabel(singleCall.direction)}
                  </Typography>
                )}
              </Box>
            </Box>
            <Box display="flex" gap={1}>
              {singleCall && (singleCall.state === 'incoming' || singleCall.state === 'waiting') && (
                <Button
                  variant="contained"
                  color="inherit"
                  sx={{ color: 'success.main', bgcolor: 'white' }}
                  startIcon={<Call />}
                  onClick={() => void handleAnswer(singleCall)}
                >
                  接听
                </Button>
              )}
              <Button variant="contained" color="error" startIcon={<CallEnd />} onClick={() => void handleHangupAll()}>
                挂断{calls.length > 1 ? '全部' : ''}
              </Button>
            </Box>
          </Box>
        </Paper>
      </Fade>

      {/* 通话中才出现的按键面板：复用拨号盘布局，但直接向通话下发 DTMF。 */}
      {singleCall && singleCall.state === 'active' && (
        <Card variant="outlined" sx={{ mb: 2 }}>
          <CardContent>
            <Box display="flex" alignItems="center" gap={1} mb={1.5}>
              <Dialpad fontSize="small" color="primary" />
              <Typography variant="subtitle2" fontWeight={600}>通话中按键（DTMF）</Typography>
            </Box>
            <Box display="flex" flexWrap="wrap" gap={1}>
              {['1', '2', '3', '4', '5', '6', '7', '8', '9', '*', '0', '#'].map((digit) => (
                <Button
                  key={digit}
                  variant="outlined"
                  size="small"
                  onClick={() => void handleDtmf(digit)}
                  sx={{ minWidth: 48, height: 48, borderRadius: 2, fontSize: '1.1rem' }}
                >
                  {digit}
                </Button>
              ))}
            </Box>
          </CardContent>
        </Card>
      )}

      <Tabs value={tabValue} onChange={(_, value: number) => setTabValue(value)} sx={{ mb: 2 }}>
        <Tab icon={<Dialpad />} label="拨号" iconPosition="start" />
        <Tab icon={<History />} label="通话记录" iconPosition="start" />
      </Tabs>

      {tabValue === 0 && (
        <Card>
          <CardContent>
            <Box display="flex" flexDirection="column" alignItems="center" maxWidth={320} mx="auto">
              <TextField
                fullWidth
                variant="standard"
                value={dialNumber}
                onChange={(event) => setDialNumber(event.target.value)}
                placeholder="输入电话号码"
                inputProps={{ inputMode: 'tel', style: { textAlign: 'center', fontSize: '1.5rem' } }}
                InputProps={{
                  endAdornment: dialNumber ? (
                    <IconButton size="small" onClick={() => setDialNumber((prev) => prev.slice(0, -1))}>
                      <Backspace />
                    </IconButton>
                  ) : null,
                }}
                sx={{ mb: 3 }}
              />

              <Box sx={{ width: '100%' }}>
                {dialpadButtons.map((row) => (
                  <Box key={row.join('')} display="flex" justifyContent="center" gap={2} mb={1.5}>
                    {row.map((digit) => (
                      <Button
                        key={digit}
                        variant="outlined"
                        onClick={() => handleDialpadPress(digit)}
                        sx={{ width: 72, height: 72, borderRadius: '50%', fontSize: '1.5rem', fontWeight: 500 }}
                      >
                        {digit}
                      </Button>
                    ))}
                  </Box>
                ))}
              </Box>

              <Button
                variant="contained"
                color="success"
                size="large"
                startIcon={dialLoading ? <CircularProgress size={20} color="inherit" /> : <PhoneIcon />}
                onClick={() => void handleDial()}
                disabled={dialLoading || !dialNumber.trim()}
                sx={{ mt: 2, width: 160, height: 56, borderRadius: 28 }}
              >
                {dialLoading ? '拨号中' : '拨打'}
              </Button>
            </Box>
          </CardContent>
        </Card>
      )}

      {tabValue === 1 && (
        <Card>
          <CardContent>
            <Box display="flex" gap={2} mb={2} flexWrap="wrap">
              <Paper sx={{ p: 1.5, flex: 1, minWidth: 80 }}>
                <Typography variant="h6" color="primary" fontWeight={600}>{callStats.total}</Typography>
                <Typography variant="caption" color="text.secondary">总计</Typography>
              </Paper>
              <Paper sx={{ p: 1.5, flex: 1, minWidth: 80 }}>
                <Typography variant="h6" color="success.main" fontWeight={600}>{callStats.incoming}</Typography>
                <Typography variant="caption" color="text.secondary">来电</Typography>
              </Paper>
              <Paper sx={{ p: 1.5, flex: 1, minWidth: 80 }}>
                <Typography variant="h6" color="info.main" fontWeight={600}>{callStats.outgoing}</Typography>
                <Typography variant="caption" color="text.secondary">拨出</Typography>
              </Paper>
              <Paper sx={{ p: 1.5, flex: 1, minWidth: 80 }}>
                <Typography variant="h6" color="error.main" fontWeight={600}>{callStats.missed}</Typography>
                <Typography variant="caption" color="text.secondary">未接</Typography>
              </Paper>
            </Box>

            <Box display="flex" justifyContent="space-between" alignItems="center" mb={2}>
              <Typography variant="subtitle1" fontWeight={600}>通话记录 ({callHistory.length})</Typography>
              <Box display="flex" gap={1}>
                <IconButton color="primary" onClick={() => void fetchCallHistory()} disabled={historyLoading}>
                  {historyLoading ? <CircularProgress size={20} /> : <Refresh />}
                </IconButton>
                {callHistory.length > 0 && (
                  <Button variant="outlined" color="error" size="small" startIcon={<DeleteSweep />} onClick={() => setClearDialogOpen(true)}>
                    清空
                  </Button>
                )}
              </Box>
            </Box>

            {historyLoading && callHistory.length === 0 ? (
              <Box display="flex" justifyContent="center" py={4}>
                <CircularProgress />
              </Box>
            ) : callHistory.length === 0 ? (
              <Alert severity="info">暂无通话记录</Alert>
            ) : (
              <List sx={{ maxHeight: 460, overflow: 'auto' }}>
                {callHistory.map((record) => (
                  <ListItem key={record.id} divider>
                    <ListItemAvatar>
                      <Avatar sx={{ bgcolor: record.direction === 'missed' ? 'error.light' : record.direction === 'incoming' ? 'success.light' : 'primary.light' }}>
                        {getCallIcon(record.direction, record.answered)}
                      </Avatar>
                    </ListItemAvatar>
                    <ListItemText
                      primary={
                        <Box display="flex" alignItems="center" gap={1} flexWrap="wrap">
                          <Typography variant="body1" fontWeight={600}>{record.phone_number || '未知号码'}</Typography>
                          <Chip label={directionLabel(record.direction)} size="small" variant="outlined" />
                          {record.duration > 0 && <Chip label={formatDuration(record.duration)} size="small" variant="outlined" />}
                        </Box>
                      }
                      secondary={formatTime(record.start_time)}
                    />
                    <ListItemSecondaryAction>
                      <Box display="flex" gap={0.5}>
                        <Tooltip title="重拨">
                          <IconButton size="small" color="primary" onClick={() => void handleDial(record.phone_number)} disabled={dialLoading || !record.phone_number}>
                            <Call fontSize="small" />
                          </IconButton>
                        </Tooltip>
                        <Tooltip title="填入拨号盘">
                          <IconButton size="small" color="info" onClick={() => handleFillFromHistory(record.phone_number)} disabled={!record.phone_number}>
                            <AddCircleOutline fontSize="small" />
                          </IconButton>
                        </Tooltip>
                        <Tooltip title="删除">
                          <IconButton size="small" color="error" onClick={() => void handleDeleteRecord(record.id)}>
                            <Delete fontSize="small" />
                          </IconButton>
                        </Tooltip>
                      </Box>
                    </ListItemSecondaryAction>
                  </ListItem>
                ))}
              </List>
            )}
          </CardContent>
        </Card>
      )}

      <Dialog open={clearDialogOpen} onClose={() => setClearDialogOpen(false)}>
        <DialogTitle>确认清空</DialogTitle>
        <DialogContent>
          <Typography>确定要清空所有通话记录吗？此操作不可撤销。</Typography>
        </DialogContent>
        <DialogActions>
          <Button onClick={() => setClearDialogOpen(false)}>取消</Button>
          <Button onClick={() => void handleClearHistory()} color="error" variant="contained">确认清空</Button>
        </DialogActions>
      </Dialog>
    </Box>
  )
}
